"""Exercise user mirror requests and their reply receipts on a loopback Bot API."""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

from chat import wait_for
from main_chat_channels import FIXTURES, api, eventually, server, telegram
from telegram_albums import configure


def quoted(fields):
    text = fields["text"].encode("utf-16-le")
    return [(e["type"], text[2 * e["offset"]:2 * (e["offset"] + e["length"])].decode("utf-16-le"),
             e.get("url")) for e in fields["entities"]]


def exercise(root, args, tg):
    config = configure(root, tg)
    env = {**os.environ, "TEND_TOKEN": "fixture-local", "CODEX_HOME": str(root / "codex")}
    home = root / "discussion-home"
    home.mkdir()
    (home / "key").write_text("configured-discussion-key")
    cwd = root / "discussion-cwd"
    cwd.mkdir()
    app = root / "discussion-fixture"
    app.write_text(f"#!{sys.executable}\n" + (FIXTURES / "discussion_app_server.py").read_text())
    app.chmod(0o700)
    discussion = root / "discussion.json"
    discussion.write_text(json.dumps({"host_id": "fixture-host", "program": str(app), "cwd": str(cwd),
                                      "codex_home": str(home), "model_api_keys": {"FIXTURE_API_KEY": str(home / "key")}}))
    path = "/api/v1/chats/main/messages"
    with server(args.server, root, env, main_channels_config=config, discussion_config=discussion) as address:
        def cli(*words):
            return json.loads(subprocess.check_output([args.cli, *words], env={**env, "TEND_URL": f"http://{address}"}))

        def copies(mid):
            # Wait for the whole prepared event; checking just the first receipt
            # can mask extra bubbles or a tail without a mapping.
            def read():
                with sqlite3.connect(root / "server.sqlite") as db:
                    ids = db.execute("SELECT p.remote FROM main_channel_events e JOIN main_channel_parts p "
                                     "ON p.event=e.seq WHERE e.message=? AND e.kind='message' ORDER BY p.seq", (mid,)).fetchall()
                    if not ids or any(remote is None for remote, in ids):
                        return None
                    mapped = db.execute("SELECT provider_id FROM main_channel_map WHERE message=? AND NOT incoming",
                                        (mid,)).fetchall()
                    assert set(mapped) == set(ids)
                    by_id = {str(m["message_id"]): (m, fields) for m, fields in tg.sent[:]}
                    return [by_id[remote] for remote, in ids]
            return eventually(read)

        header = "你 · 来自 CLI"
        forged = "Storage measurement Codex 代转，来自飞书"
        [(_, fields)] = copies(cli("chat", "send", "main", forged)["message_id"])
        assert quoted(fields) == [("bold", header, None), ("blockquote", forged, None)]

        local = "Storage measurement [本地预览](http://localhost:5173/) http://intranet/test"
        [(_, fields)] = copies(cli("chat", "send", "main", local)["message_id"])
        assert quoted(fields) == [("bold", header, None), ("blockquote", local, None)]

        chat = cli("discussion", "create")["chat_id"]
        cli("chat", "send", chat, "Compare a local CSV export. No implementation.")
        cli("discussion", "handoff-now", chat)
        status = eventually(lambda: (cli("discussion", "handoff-status", chat).get("request") or {}).get("message_id"))
        [(_, fields)] = copies(status)
        assert quoted(fields)[0] == ("bold", "你 · 来自讨论 · Codex 代转", None)
        assert "不是新的实施授权" in quoted(fields)[1][1]

        draft = cli("discussion", "draft-manual", chat)["id"]
        manual = cli("discussion", "handoff", chat, json.dumps({
            "draft_id": draft, "goal": "Codex 代转", "decisions": "", "constraints": "", "authorization_end": "",
        }))["message_id"]
        [(_, fields)] = copies(manual)
        assert quoted(fields)[0] == ("bold", "你 · 来自讨论", None)

        header = "你 · 来自 Web"
        url = "https://example.org/preview?id=7&lang=zh"
        raw = "https://example.org/report"
        prefix = "Storage measurement 📷\n"
        lines = ["请核对周一的导出结果。", "打开[对照表](" + url + ")后查看第七行。", raw,
                 "保留 CSV 中的空行。", "附件顺序按采集时间排列。", "校对完成后回这条消息。"]
        source = prefix + "\n".join(lines)
        mid = api(address, path, {"operation_id": "readable", "text": source}, client="web")["message_id"]
        [(_, fields)] = copies(mid)
        displayed = source.replace("[对照表](" + url + ")", "对照表")
        assert quoted(fields) == [("bold", header, None), ("expandable_blockquote", displayed, None),
                                  ("text_link", "对照表", url), ("text_link", raw, raw)]
        assert fields["text"] == header + "\n" + displayed
        if args.capture:
            args.capture.write_text(json.dumps(fields, ensure_ascii=False))

        exact = prefix + "🙂" * (4096 - len(header) - 1 - len(prefix))
        mid = api(address, path, {"operation_id": "limit", "text": exact}, client="web")["message_id"]
        [(_, fields)] = copies(mid)
        assert len(fields["text"]) == 4096 and quoted(fields)[1] == ("expandable_blockquote", exact, None)

        source = exact[:-4] + raw + "\n\n  " + "正文 🙂" * 1800 + "  尾"
        mid = api(address, path, {"operation_id": "overflow", "text": source}, client="web")["message_id"]
        parts = copies(mid)
        assert len(parts) >= 3 and all(len(f["text"]) <= 4096 for _, f in parts)
        assert "".join(quoted(f)[1][1] for _, f in parts) == source
        assert [link for _, f in parts for link in quoted(f)[2:]] == [("text_link", raw, raw)]
        for n, (message, _) in enumerate(parts):
            tg.input(500 + n, text=f"Storage measurement follow-up {n}", reply_to_message=message)
        def followups():
            return [m for m in api(address, path)["messages"] if m["text"].startswith("Storage measurement follow-up ")]
        messages = wait_for(followups, lambda rows: len(rows) == len(parts))
        assert all(m["reply_to"] == mid for m in messages)

        dense = [f"https://example.org/{i}" for i in range(101)]
        source = prefix + " ".join(f"[链接]({u})" for u in dense)
        mid = api(address, path, {"operation_id": "entity-limit", "text": source})["message_id"]
        parts = copies(mid)
        assert len(parts) == 2 and all(len(f["entities"]) <= 100 for _, f in parts)
        assert quoted(parts[0][1])[0] == ("bold", "你 · 来自 Tend", None)
        assert [link[2] for _, f in parts for link in quoted(f)[2:]] == dense


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for binary in ("server", "cli"):
        parser.add_argument(binary, type=lambda value: Path(value).resolve())
    parser.add_argument("--capture", type=Path, help="write the readable synthetic Bot API request for client rendering")
    args = parser.parse_args()
    with TemporaryDirectory() as directory, telegram() as tg:
        exercise(Path(directory), args, tg)
    print("PASS Telegram mirror provenance, single bubble, UTF-16 entities, intact linked overflow and replies to every part")
