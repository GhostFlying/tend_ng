"""A real Tend Server and Router, with isolated Telegram and Feishu transports."""
import argparse
import base64
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import shutil
import sqlite3
import sys
from tempfile import TemporaryDirectory
import time

from chat import server, wait_for

FIXTURES = Path(__file__).resolve().parents[1] / "fixtures"
sys.path.insert(0, str(FIXTURES))
from main_channel_telegram import telegram
from feishu_event_stream import publish


class Channels:
    def __init__(self, root, tg):
        self.root = root
        self.tg = tg
        self.file = root / "main-channels.json"
        self.lark = root / "lark-messages"
        self.lark.mkdir()
        (root / "lark-files").mkdir()
        mock = root / "lark-cli"
        shutil.copyfile(FIXTURES / "main_channel_lark.py", mock)
        mock.chmod(0o700)
        shutil.copyfile(FIXTURES / "feishu_event_stream.py", root / "feishu_event_stream.py")
        token = root / "tg-token"
        token.write_text("123:fixture")
        token.chmod(0o600)
        self.file.write_text(json.dumps({
            "telegram": {"token_file": str(token), "user_id": 42, "chat_id": 42, "api_base": tg.url},
            "feishu": {"cli": str(mock), "app_id": "cli_fixture", "chat_id": "oc_fixture",
                       "owner_open_id": "ou_owner"},
        }))

    def feishu_input(self, mid, content, kind="text", parent=None, *, listed=True):
        row = {"message_id": mid, "chat_id": "oc_fixture", "create_time": str(int(time.time() * 1000)),
               "sender": {"id": "ou_owner", "id_type": "open_id", "sender_type": "user"},
               "msg_type": kind, "body": {"content": json.dumps(content)}, "parent_id": parent}
        if listed:
            staging = self.root / "pending-input.json"
            staging.write_text(json.dumps(row))
            staging.replace(self.lark / mid)
        publish(self.root, "im.message.receive_v1", {
            "chat_id": "oc_fixture", "chat_type": "p2p", "sender_id": "ou_owner",
            "sender_type": "user", "message_id": mid, "message_type": kind,
            "create_time": row["create_time"], "reply_to": parent, "content": content.get("text", ""),
        })

    def feishu_sent(self):
        messages = [json.loads(p.read_text()) for p in self.lark.glob("om_*") if not p.suffix]
        return [r for r in messages if r["sender"]["sender_type"] == "app"]

    def feishu_text(self, substring):
        rows = [r for r in self.feishu_sent() if substring in r["body"]["content"]]
        assert len(rows) <= 1, rows
        return next(iter(rows), None)

    def telegram_text(self, substring):
        hits = [(msg, fields) for msg, fields in self.tg.sent if substring in (fields.get("text") or fields.get("rich_message", {}).get("markdown", ""))]
        assert len(hits) <= 1, hits
        return next(iter(hits), None)


def api(address, path, data=None, *, client=None):
    conn = HTTPConnection(address, timeout=6)
    try:
        conn.request("GET" if data is None else "POST", path, json.dumps(data) if data is not None else None,
                     {"Authorization": "Bearer fixture-local", "Content-Type": "application/json",
                      **({"X-Tend-Chat-Client": client} if client else {})})
        reply = conn.getresponse()
        body = reply.read()
        assert 200 <= reply.status < 300, (reply.status, path, body)
        return json.loads(body) if "application/json" in (reply.getheader("Content-Type") or "") else body
    finally:
        conn.close()


def eventually(read):
    return wait_for(read, bool, timeout=35)


def exercise(root, binary, tg):
    bridge = Channels(root, tg)
    env = {**os.environ, "TEND_TOKEN": "fixture-local", "CODEX_HOME": str(root / "codex")}
    path = "/api/v1/chats/main/messages"
    with server(binary, root, env, main_channels_config=bridge.file) as address:
        # A deep link's pairing argument is local even if Telegram redelivers the command.
        start = "/start@fixture_bot private-pairing-fixture"
        tg.input(30, text=start)
        tg.input(30, text=start)
        eventually(lambda: bridge.telegram_text("已连接 Tend 主会话"))
        first = api(address, path, {"operation_id": "original-web-op", "text": "Hello, Tend."}, client="web")["message_id"]
        for channel in (bridge.feishu_text, bridge.telegram_text):
            eventually(lambda: channel("Hello, Tend."))
            eventually(lambda: channel("Hello from the Router."))
        _, web = bridge.telegram_text("Hello, Tend.")
        assert web["text"] == "你 · 来自 Web\nHello, Tend."
        assert [e["type"] for e in web["entities"]] == ["bold", "blockquote"]
        assert "entities" not in bridge.telegram_text("Hello from the Router.")[1]
        bridge.feishu_input("om_user_one", {"text": "Next input."})
        tg_message, mirror = eventually(lambda: bridge.telegram_text("Next input."))
        assert mirror["text"] == "你 · 来自飞书\nNext input."
        assert mirror["disable_notification"] is True, mirror
        eventually(lambda: bridge.telegram_text("The next input was consumed."))
        eventually(lambda: bridge.feishu_text("The next input was consumed."))
        assert not bridge.feishu_text("Next input.")

        # Quote a foreign-origin user's mirror. The canonical quote targets the actual Feishu input.
        tg.input(70, text="Keep going.", reply_to_message=tg_message)
        seen = eventually(lambda: bridge.feishu_text("Keep going."))
        assert seen["parent_id"] == "om_user_one", seen
        eventually(lambda: bridge.feishu_text("The queue continued."))
        eventually(lambda: bridge.telegram_text("The queue continued."))
        assert not bridge.feishu_text("private-pairing-fixture")
        assert not bridge.telegram_text("private-pairing-fixture")
        assert sum("已连接 Tend 主会话" in fields.get("text", "") for _, fields in tg.sent) == 1
        assert not bridge.telegram_text("Keep going.")

        # A platform redelivery of the same human message with a distinct update ID cannot rerun it.
        tg.input(70, text="Keep going.", reply_to_message=tg_message)
        tg.input(71, text="Hold this turn.")
        eventually(lambda: bridge.feishu_text("Hold this turn."))
        timeline = api(address, path)["messages"]
        user = [m for m in timeline if m["author"] == "user"]
        assert [m["text"] for m in user] == ["Hello, Tend.", "Next input.", "Keep going.", "Hold this turn."], user
        assert user[0]["id"] == first and user[2]["reply_to"] == user[1]["id"], user

        # One temporarily unavailable destination must not block the main turn or the healthy DM.
        (root / "lark-unavailable").touch()
        (root / "app.release").touch()
        eventually(lambda: bridge.telegram_text("The held turn finished."))
        assert not bridge.feishu_text("The held turn finished.")
    (root / "lark-offline").touch()
    origin = "https://tend.example"
    with server(binary, root, env, main_channels_config=bridge.file, web_origin=origin) as address:
        api(address, path, {"operation_id": "web-online-while-lark-is-down", "text": "Another chat."})
        eventually(lambda: bridge.telegram_text("The other chat can continue."))
        (root / "lark-unavailable").unlink()
        (root / "lark-offline").unlink()
        eventually(lambda: bridge.feishu_text("The held turn finished."))
        eventually(lambda: bridge.feishu_text("The other chat can continue."))
        timeline = api(address, path)["messages"]
        assert len([m for m in timeline if m["text"] == "Keep going."]) == 1
        assert len([m for m in timeline if m["text"] == "The held turn finished."]) == 1
        with sqlite3.connect(root / "app.sqlite") as app:
            assert app.execute("SELECT count(*) FROM start_requests WHERE input='Keep going.'").fetchone() == (1,)

        # Feishu document -> canonical original and Telegram native multipart body.
        original = b"native file\x00from feishu"
        (root / "lark-files" / "file_original").write_bytes(original)
        bridge.feishu_input("om_file", {"file_key": "file_original", "file_name": "notes.bin",
                                        "file_size": len(original)}, kind="file")
        eventually(lambda: any(fields.get("document") == original for _, fields in tg.sent))

        # Telegram photo -> canonical original and Feishu uploaded image, including the router's image input.
        picture = base64.b64decode(
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIs"
            "IxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIy"
            "MjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAADAAQDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAA"
            "AAb/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFAEBAAAAAAAAAAAAAAAAAAAABf/EABQRAQAAAAAAAAAAAAAAAAAA"
            "AAD/2gAMAwEAAhEDEQA/AIMA0Af/2Q=="
        )
        tg.resources["original.jpg"] = picture
        tg.input(99, caption="Storage measurement photo input",
                 photo=[{"width": 4, "height": 3, "file_id": "original.jpg", "file_size": len(picture)}])
        image = eventually(lambda: next((r for r in bridge.feishu_sent() if r["msg_type"] == "image"), None))
        key = json.loads(image["body"]["content"])["image_key"]
        assert (root / "lark-files" / key).read_bytes() == picture
        for name, content in (("telegram-99.jpg", picture), ("notes.bin", original)):
            rows = api(address, path)["messages"]
            [upload] = [a for m in rows if m["author"] == "user" for a in m.get("artifacts", []) if a["name"] == name]
            assert upload["available"] and api(address, "/api/v1/artifacts/" + upload["id"]) == content
        eventually(lambda: sum(m["text"] == "Read the attached originals." for m in api(address, path)["messages"]) == 2)

        # A Router report reaches both native rich formats, with its named links and code intact.
        prompt = "Show the Markdown report."
        markdown = json.loads((FIXTURES / "chat.json").read_text())[prompt]["answer"]
        api(address, path, {"operation_id": "web-markdown", "text": prompt})
        _, telegram_fields = eventually(lambda: bridge.telegram_text("example.org/issues/219"))
        feishu = eventually(lambda: bridge.feishu_text("example.org/issues/219"))
        assert telegram_fields["rich_message"]["markdown"] == markdown
        assert feishu["msg_type"] == "post"
        feishu_body = json.loads(feishu["body"]["content"])["zh_cn"]["content"]
        assert feishu_body == [[{"tag": "md", "text": telegram_fields["rich_message"]["markdown"]}]]

        for number, title in enumerate(["Plan [RFC]", "Another Issue"], start=1):
            issue = api(address, "/api/v1/issues", {"operation_id": f"issue-{number}", "prompt": title,
                                                    "title": title, "record_only": True})
            assert issue["short_number"] == number
        prompt = "Check delivery for #1."
        source = json.loads((FIXTURES / "chat.json").read_text())[prompt]["answer"]
        api(address, path, {"operation_id": "issue-links", "text": prompt}, client="web")
        expected = rf"PR #2 delivered [#1 Plan \[RFC\]]({origin}/issues/1). See [#1]({origin}/issues/1) again; #2 is external."
        _, fields = eventually(lambda: bridge.telegram_text("PR #2 delivered"))
        post = eventually(lambda: bridge.feishu_text("PR #2 delivered"))
        assert fields["rich_message"]["markdown"] == expected
        assert json.loads(post["body"]["content"])["zh_cn"]["content"] == [[{"tag": "md", "text": expected}]]
        assert bridge.telegram_text(prompt)[1]["text"].endswith(prompt)
        reply = next(m for m in api(address, path)["messages"] if m["text"].startswith("PR #2 delivered"))
        assert reply["text"] == source


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda x: Path(x).resolve())
    args = parser.parse_args()
    with TemporaryDirectory(prefix="tend-main-channels-") as directory, telegram() as tg:
        exercise(Path(directory), args.server, tg)
    print("PASS Main Chat mirrored input, quotes, offline restart, file and photo bytes, and single Router receipt")
