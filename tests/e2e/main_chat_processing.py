"""Run identical main Chat inputs from three channels through the real serial Router."""
import argparse
import os
from pathlib import Path
import sqlite3
import subprocess
from tempfile import TemporaryDirectory

from fixture_sql import register_full_runner
from chat import server
from main_chat_channels import Channels, FIXTURES, api, eventually, telegram


def exercise(binary, root, tg, screenshot):
    channels = Channels(root, tg)
    env = {**os.environ, "TEND_TOKEN": "fixture-local", "CODEX_HOME": str(root / "codex")}
    path = "/api/v1/chats/main/messages"
    text = "请核对这份结果。"
    files = root / "lark-files"

    def gate(name):
        (root / name).touch()

    def seen(name):
        eventually((root / name).exists)

    def instance():
        return server(binary, root, env, main_channels_config=channels.file,
                      router_fixture=FIXTURES / "router_feedback_app_server.py",
                      web_dir=FIXTURES.parents[1] / "web/dist" if screenshot else None)

    def target(source, platform):
        with sqlite3.connect(root / "server.sqlite") as db:
            row = db.execute("SELECT provider_id FROM main_channel_map m JOIN main_channel_bindings b "
                             "ON b.id=m.binding WHERE m.message=? AND b.platform=? ORDER BY m.rowid LIMIT 1",
                             (source, platform)).fetchone()
            return row[0] if row else None

    def displayed(address, source):
        page = api(address, path)
        row = next(m for m in page["messages"] if m["id"] == source)
        if row["router_state"] in ("completed", "failed"):
            return row["router_state"]
        if page["main_queue"]["first_pending"] == row["main_queue_seq"]:
            return page["main_queue"]["activity"] or "received"
        return "received"

    def marked(target):
        return (files / f"reaction-{target}").exists()

    gate("processing-case")
    gate("lark-unavailable")
    with instance() as address:
        register_full_runner(root/"server.sqlite", ["lynx"], {"investigation": []})
        tg.input(71, text=text)
        seen("attempt-A")
        [first] = api(address, path)["messages"]
        a = first["id"]
        b = api(address, path, {"operation_id": "b-from-web", "text": text}, client="web")["message_id"]
        assert a != b and displayed(address, a) == displayed(address, b) == "received"
        assert not tg.reactions
        gate("start-A")
        eventually(lambda: displayed(address, a) == "processing" and (71, True) in tg.reactions)
        assert displayed(address, b) == "received"
        if screenshot:
            subprocess.run(["node", FIXTURES.parents[1] / "web/tests/main-chat-processing.mjs",
                            address, a, b, screenshot], env=env, check=True, timeout=20)
        gate("drop-reaction-POST")
        (root / "lark-unavailable").unlink()
        fa = eventually(lambda: target(a, "feishu"))
        fb = eventually(lambda: target(b, "feishu"))
        tb = int(eventually(lambda: target(b, "telegram")))
        eventually(lambda: marked(fa) and channels.feishu_text("正在核对结果。"))
        assert not marked(fb) and tg.reactions == [(71, True)]
        # Redelivered original + lost reaction response, with A still held.
        tg.input(71, text=text)
        def reconciled():
            with sqlite3.connect(root / "server.sqlite") as db:
                return db.execute("SELECT sum(applied) FROM main_processing_reactions WHERE source=?", (a,)).fetchone() == (2,)
        eventually(reconciled)
        tg.unavailable = True
        gate("finish-A")
        seen("attempt-B")
        eventually(lambda: channels.feishu_text("已核对。") and not marked(fa))
        assert tg.reactions == [(71, True)] and displayed(address, b) == "received"
        tg.unavailable = False
        eventually(lambda: (71, False) in tg.reactions and channels.telegram_text("已核对。"))
        gate("start-B")
        eventually(lambda: marked(fb) and (tb, True) in tg.reactions)
        assert displayed(address, b) == "processing"
        gate("lark-unavailable")
        gate("dispatch-B")
        eventually(lambda: (tb, False) in tg.reactions and displayed(address, b) == "accepted")
        assert marked(fb) and not channels.feishu_text("已受理派发")
        (root / "lark-unavailable").unlink()
        gate("drop-reaction-DELETE")
        eventually(lambda: channels.feishu_text("已受理派发") and not marked(fb))
        gate("finish-B")
        eventually(lambda: displayed(address, b) == "completed")
        tg.unavailable = True
        channels.feishu_input("om_third", {"text": text})
        seen("attempt-C")
        gate("start-C")
        eventually(lambda: marked("om_third"))
        gate("lark-offline")
        gate("finish-C")
        def failed():
            rows = api(address, path)["messages"]
            return next((r["id"] for r in rows if r["router_state"] == "failed"), None)
        c = eventually(failed)
        assert not target(c, "telegram") and marked("om_third")

    tg.unavailable = False
    (root / "lark-offline").unlink()
    with instance() as address:
        eventually(lambda: target(c, "telegram") and not marked("om_third"))
        with sqlite3.connect(root / "server.sqlite") as db:
            eventually(lambda: not db.execute("SELECT 1 FROM main_processing_reactions").fetchall())
        assert tg.reactions == [(71, True), (71, False), (tb, True), (tb, False)]
        assert (files / "reaction-log").read_text().splitlines() == [
            f"POST {fa}", f"DELETE {fa}", f"POST {fb}", f"DELETE {fb}", "POST om_third", "DELETE om_third"]
        rows = api(address, path)["messages"]
        assert [r["id"] for r in rows if r["author"] == "user"] == [a, b, c]
        assert [r["reply_to"] for r in rows if r["author"] == "router"] == [a, a, b]


def album_and_slow_reaction(binary, root, tg):
    channels = Channels(root, tg)
    env = {**os.environ, "TEND_TOKEN": "fixture-local", "CODEX_HOME": str(root / "codex")}
    path = "/api/v1/chats/main/messages"
    tg.resources["photo.jpg"] = b"fixture"
    photo = [{"file_id": "photo.jpg", "width": 4, "height": 4, "file_size": 7}]
    tg.hold_reaction_on = 70
    for name in ("processing-case", "hold-progress", "hold-reaction-list", "start-A", "start-B", "start-C"):
        (root / name).touch()
    with server(binary, root, env, main_channels_config=channels.file,
                router_fixture=FIXTURES / "router_feedback_app_server.py") as address:
        register_full_runner(root/"server.sqlite", ["lynx"], {"investigation": []})

        def users():
            return [m for m in api(address, path)["messages"] if m["author"] == "user"]

        def feishu_reaction(source):
            with sqlite3.connect(root / "server.sqlite") as db:
                row = db.execute("SELECT m.provider_id FROM main_channel_map m JOIN main_channel_bindings b "
                                 "ON b.id=m.binding WHERE m.message=? AND b.platform='feishu' ORDER BY m.rowid LIMIT 1",
                                 (source,)).fetchone()
                return row and (root / "lark-files" / f"reaction-{row[0]}").exists()

        tg.input(70, caption="检查图片", photo=photo)
        try:
            assert tg.reaction_started.wait(timeout=15)
            eventually((root / "reaction-list-started").exists)
            (root / "publish-progress").touch()
            tg.input(71, caption="检查图片", photo=photo, media_group_id="album")
            tg.input(72, caption="检查图片", photo=photo, media_group_id="album")
            eventually(lambda: len(users()) == 3 and channels.telegram_text("正在核对结果。"))
            a, b, c = users()
            assert len({m["id"] for m in (a, b, c)}) == 3
            assert all(m["artifacts"] for m in (a, b, c))
            (root / "finish-A").touch()
            eventually(lambda: channels.telegram_text("已核对。") and channels.feishu_text("已核对。"))
            (root / "hold-reaction-list").unlink()
            log = root / "lark-files" / "reaction-log"
            eventually(lambda: feishu_reaction(b["id"]) and log.exists())
            assert len(log.read_text().splitlines()) == 1
            assert not feishu_reaction(c["id"])
            # Even the final reply and the next native start passed the held add.
            assert not tg.reactions
        finally:
            tg.release_reaction.set()
        eventually(lambda: (70, False) in tg.reactions)
        (root / "dispatch-B").touch()
        eventually(lambda: channels.telegram_text("已受理派发") and not feishu_reaction(b["id"]))
        (root / "finish-B").touch()
        eventually(lambda: feishu_reaction(c["id"]))
        assert not feishu_reaction(b["id"])
        (root / "finish-C").touch()
        eventually(lambda: users()[-1]["router_state"] == "failed" and not feishu_reaction(c["id"]))
        assert tg.reactions == [(70, True), (70, False)]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--screenshot", type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    with TemporaryDirectory(prefix="tend-processing-") as tmp, telegram() as tg:
        exercise(args.server, Path(tmp), tg, args.screenshot)
    with TemporaryDirectory(prefix="tend-processing-album-") as tmp, telegram() as tg:
        album_and_slow_reaction(args.server, Path(tmp), tg)
    print("PASS slow reaction isolation, in-flight cleanup, single photo and independent album member inputs")
    print("PASS identical originals, native start, progress, per-channel final/dispatch, lost receipts, late copies and restart")
