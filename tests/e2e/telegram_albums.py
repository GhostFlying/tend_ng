"""Real main Chat outbox and Telegram multipart requests with an isolated Bot API."""

import argparse
from contextlib import ExitStack, closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
from tempfile import TemporaryDirectory
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

from chat import server, wait_for
from file_delivery import case, runner
from main_channel_telegram import telegram

CHAT = "/api/v1/chats/main/messages"
CHANNELS = "/api/v1/chats/main/channels"
TOKEN = "telegram-album-fixture"


def api(address, path, body=None, *, method=None, status=200):
    content_type = "application/octet-stream" if isinstance(body, bytes) else "application/json"
    if isinstance(body, dict):
        body = json.dumps(body).encode()
    request = Request(f"http://{address}{path}", data=body, method=method, headers={
        "Authorization": f"Bearer {TOKEN}", "Content-Type": content_type,
    })
    try:
        with urlopen(request, timeout=5) as response:
            assert response.status == status, (path, response.status)
            return json.load(response) if response.headers.get_content_type() == "application/json" else response.read()
    except HTTPError as error:
        with error:
            detail = error.read()
            assert error.code == status, (path, error.code, detail)
            return json.loads(detail)


def configure(root, tg):
    token = root / "telegram-token"
    token.write_text("123:fixture")
    token.chmod(0o600)
    config = root / "main-channels.json"
    config.write_text(json.dumps({
        "telegram": {"token_file": str(token), "user_id": 42, "chat_id": 42, "api_base": tg.url},
    }))
    return config


def publish(address, operation, originals):
    ids = []
    for i, (name, content) in enumerate(originals):
        path = f"/api/v1/chats/main/uploads/{operation}-{i}?" + urlencode({"name": name})
        ids.append(api(address, path, content, method="PUT")["id"])
    mid = api(address, CHAT, {
        "operation_id": operation, "text": f"Storage measurement {operation} originals.", "attachment_ids": ids,
    })["message_id"]
    return mid, ids


def photos(count, label):
    return [(f"{label}-{i}.png", case.tagged_png(f"{label}-{i}".encode())) for i in range(count)]


def media_requests(tg):
    requests = []
    for method, fields in tg.requests[:]:
        if method == "sendPhoto":
            requests.append((method, [fields["photo"]]))
        elif method == "sendDocument":
            requests.append((method, [fields["document"]]))
        elif method == "sendMediaGroup":
            media = json.loads(fields["media"])
            requests.append((method, [fields[m["media"].removeprefix("attach://")] for m in media]))
    return requests


def wait_for_original(tg, content):
    wait_for(lambda: [f.get("photo", f.get("document")) for _, f in tg.sent[:]],
             lambda sent: content in sent, timeout=25)


def remote_messages(tg, originals):
    matches = [
        [m for m, f in tg.sent[:] if f.get("photo", f.get("document")) == content]
        for _, content in originals
    ]
    assert all(len(rows) == 1 for rows in matches), matches
    return [rows[0] for rows in matches]


def check_mappings(root, mid, ids, remotes):
    def mappings():
        with sqlite3.connect(root / "server.sqlite") as db:
            return [
                db.execute("SELECT message,artifact_id FROM main_channel_map "
                           "WHERE binding='telegram:123:42:42' AND provider_id=? AND NOT incoming",
                           (str(m["message_id"]),)).fetchone()
                for m in remotes
            ]
    wait_for(mappings, lambda rows: rows == list(zip([mid] * len(ids), ids)), timeout=25)


def wait_for_router_replies(root, sources):
    source_ids = json.dumps(sorted(sources))

    def missing_replies():
        with sqlite3.connect(root / "server.sqlite") as db:
            delivered = {source for source, in db.execute("""
                SELECT source.id FROM chat_messages source
                JOIN router_inputs i ON i.message_seq=source.seq AND i.outcome='completed'
                JOIN chat_messages reply ON reply.reply_to=source.id AND reply.native_item_id IS NOT NULL
                JOIN main_channel_map m ON m.message=reply.id AND m.binding='telegram:123:42:42'
                WHERE NOT m.incoming AND m.artifact_id IS NULL
                  AND source.id IN (SELECT value FROM json_each(?))
            """, (source_ids,))}
            return sources - delivered

    wait_for(missing_replies, lambda missing: not missing, timeout=25)


def run_outbox(root, args, tg):
    config = configure(root, tg)
    env = {**os.environ, "TEND_TOKEN": TOKEN, "CODEX_HOME": str(root / "codex")}
    single = photos(1, "single")
    three = photos(3, "three")
    many = photos(12, "many")
    mixed = photos(2, "before-doc") + [("notes.txt", b"notes between albums")] + photos(2, "after-doc")
    rejected = photos(2, "rejected")
    short = photos(3, "short")
    duplicate = photos(2, "duplicate")
    dropped = photos(2, "dropped")
    partial = {name: photos(2, name) for name in ("partial-missing", "partial-dimensions", "partial-server")}
    tg.album_outcomes.update({
        many[10][1]: "flood", rejected[0][1]: "media-parse", short[0][1]: "short",
        duplicate[0][1]: "duplicate", dropped[0][1]: "drop",
        **{originals[0][1]: name for name, originals in partial.items()},
    })
    tg.rejected_photos.add(rejected[1][1])
    with ExitStack() as restart, server(args.server, root, env, main_channels_config=config) as address:
        # Two adjacent public messages must not be turned into one album.
        one_mid, one_ids = publish(address, "one", single)
        three_mid, three_ids = publish(address, "three", three)
        many_mid, many_ids = publish(address, "many", many)
        wait_for(lambda: media_requests(tg), lambda rows: len(rows) >= 4, timeout=25)
        assert media_requests(tg)[:4] == [
            ("sendPhoto", [single[0][1]]),
            ("sendMediaGroup", [data for _, data in three]),
            ("sendMediaGroup", [data for _, data in many[:10]]),
            ("sendMediaGroup", [data for _, data in many[10:]]),
        ]
        assert all(fields["disable_notification"] == "true" for method, fields in tg.requests[:]
                   if method == "sendMediaGroup")
        three_remotes = remote_messages(tg, three)
        check_mappings(root, one_mid, one_ids, remote_messages(tg, single))
        check_mappings(root, three_mid, three_ids, three_remotes)
        check_mappings(root, many_mid, many_ids[:10], remote_messages(tg, many[:10]))
        assert len({m["media_group_id"] for m in three_remotes}) == 1

        # Keep a known rejection ready until the Server stops. A concurrent
        # retry could otherwise reclaim it between the read and the restart.
        db = restart.enter_context(closing(sqlite3.connect(root / "server.sqlite")))

        def fence_failed_tail():
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT p.album,p.state,p.error FROM main_channel_parts p "
                "JOIN main_channel_events e ON e.seq=p.event WHERE e.message=? ORDER BY p.seq DESC LIMIT 1",
                (many_mid,),
            ).fetchone()
            if row and row[0] and row[1:] == ("ready", "provider send failed"):
                return row
            db.rollback()
            return None

        wait_for(fence_failed_tail, bool)
        assert api(address, CHANNELS)["unconfirmed"] == [], "429 must be a known retryable failure"

    del tg.album_outcomes[many[10][1]]
    with server(args.server, root, env, main_channels_config=config) as address:
        wait_for_original(tg, many[-1][1])
        check_mappings(root, many_mid, many_ids, remote_messages(tg, many))
        assert media_requests(tg).count(("sendMediaGroup", [data for _, data in many[:10]])) == 1
        assert media_requests(tg).count(("sendMediaGroup", [data for _, data in many[10:]])) >= 2

        for i, remote in enumerate(three_remotes):
            tg.input(4000 + i, text=f"Storage measurement quote {i}", reply_to_message=remote)
        quoted = wait_for(lambda: [m for m in api(address, CHAT)["messages"]
                                   if m["text"].startswith("Storage measurement quote")],
                          lambda rows: len(rows) == len(three), timeout=25)
        assert [m["reply_to"] for m in quoted] == [three_mid] * len(three), quoted
        start = len(media_requests(tg))
        mixed_mid, mixed_ids = publish(address, "mixed", mixed)
        rejected_mid, rejected_ids = publish(address, "rejected", rejected)
        wait_for(lambda: media_requests(tg)[start:], lambda rows: len(rows) >= 7, timeout=25)
        assert media_requests(tg)[start:] == [
            ("sendMediaGroup", [data for _, data in mixed[:2]]),
            ("sendDocument", [mixed[2][1]]),
            ("sendMediaGroup", [data for _, data in mixed[3:]]),
            ("sendMediaGroup", [data for _, data in rejected]),
            ("sendPhoto", [rejected[0][1]]),
            ("sendPhoto", [rejected[1][1]]),
            ("sendDocument", [rejected[1][1]]),
        ]
        check_mappings(root, mixed_mid, mixed_ids, remote_messages(tg, mixed))
        check_mappings(root, rejected_mid, rejected_ids, remote_messages(tg, rejected))

        unresolved = {}
        for name, originals in (*partial.items(), ("short", short), ("duplicate", duplicate), ("dropped", dropped)):
            mid, ids = publish(address, name, originals)
            [receipt] = wait_for(lambda: [r for r in api(address, CHANNELS)["unconfirmed"]
                                         if r["message_id"] == mid], bool, timeout=25)
            assert receipt["album_size"] == len(originals)
            unresolved[name] = (mid, ids, receipt["delivery_id"])

        # Restart across the injected uncertain album sends, not across an
        # unrelated text reply that could also become unconfirmed.
        router_sources = {one_mid, three_mid, many_mid, mixed_mid, rejected_mid,
                          *(m["id"] for m in quoted), *(mid for mid, _, _ in unresolved.values())}
        wait_for_router_replies(root, router_sources)

    with server(args.server, root, env, main_channels_config=config) as address:
        for name, originals in (("short", short), ("duplicate", duplicate)):
            mid, ids, delivery = unresolved[name]
            remotes = remote_messages(tg, originals)
            remote_ids = [str(m["message_id"]) for m in remotes]
            path = f"{CHANNELS}/deliveries/{delivery}"
            with sqlite3.connect(root / "server.sqlite") as db:
                assert db.execute("SELECT count(*) FROM main_channel_map WHERE message=? AND artifact_id IS NOT NULL",
                                  (mid,)).fetchone() == (0,)
            api(address, path, {"action": "received", "provider_id": remote_ids[0]}, status=409)
            api(address, path, {"action": "received_album", "provider_ids": remote_ids[:-1]}, status=409)
            api(address, path, {"action": "received_album", "provider_ids": [remote_ids[0]] * len(ids)}, status=409)
            previous = str(three_remotes[0]["message_id"])
            api(address, path, {"action": "received_album", "provider_ids": [*remote_ids[:-1], previous]}, status=409)
            with sqlite3.connect(root / "server.sqlite") as db:
                assert db.execute("SELECT count(*) FROM main_channel_map WHERE message=? AND artifact_id IS NOT NULL",
                                  (mid,)).fetchone() == (0,), "a conflicting last receipt must roll back all members"
            for _ in range(2):
                subprocess.run([args.cli, "chat", "channels", "main", str(delivery), "received", *remote_ids],
                               env={**env, "TEND_URL": f"http://{address}"}, check=True, capture_output=True)
            api(address, path, {"action": "received_album", "provider_ids": remote_ids[::-1]}, status=409)
            api(address, path, {"action": "retry"}, status=409)
            check_mappings(root, mid, ids, remotes)
            assert media_requests(tg).count(("sendMediaGroup", [data for _, data in originals])) == 1

        mid, ids, delivery = unresolved["dropped"]
        assert all(f.get("photo") not in [data for _, data in dropped] for _, f in tg.sent[:])
        del tg.album_outcomes[dropped[0][1]]
        api(address, f"{CHANNELS}/deliveries/{delivery}", {"action": "retry"})
        wait_for_original(tg, dropped[-1][1])
        check_mappings(root, mid, ids, remote_messages(tg, dropped))
        assert media_requests(tg).count(("sendMediaGroup", [data for _, data in dropped])) == 2
        # A later album completed after restart. None of the prior partial
        # responses may split into individual sends or retry automatically.
        unknown = {r["message_id"]: r for r in api(address, CHANNELS)["unconfirmed"]}
        assert set(unknown) == {unresolved[name][0] for name in partial}
        for name, originals in partial.items():
            mid, ids, delivery = unresolved[name]
            assert unknown[mid]["delivery_id"] == delivery and unknown[mid]["album_size"] == len(ids)
            [first, second] = [content for _, content in originals]
            assert remote_messages(tg, originals[:1])[0]["media_group_id"]
            assert not any(second in (f.get("photo"), f.get("document")) for _, f in tg.sent[:])
            assert [(method, data) for method, data in media_requests(tg) if first in data or second in data] == [
                ("sendMediaGroup", [first, second]),
            ]
            with sqlite3.connect(root / "server.sqlite") as db:
                assert db.execute("SELECT count(*) FROM main_channel_map WHERE message=? AND artifact_id IS NOT NULL",
                                  (mid,)).fetchone() == (0,)
                members = db.execute("SELECT state,remote,json_extract(body,'$.content.File.id') "
                                     "FROM main_channel_parts WHERE album=? ORDER BY seq", (delivery,)).fetchall()
                assert members == [("unknown", None, id) for id in ids]


def run_report(root, args, tg):
    config = configure(root, tg)
    env = {**os.environ, "TEND_TOKEN": TOKEN, "CODEX_HOME": str(root / "codex")}
    with server(args.server, root, env, router_fixture=case.__file__, main_channels_config=config) as address:
        with runner(args.runner, root, env, address):
            # Popen does not mean the Server can dispatch to the fixture.
            wait_for(lambda: api(address, "/api/v1/agent-candidates", {
                "category": "implementation-economy", "agent_id": "writer",
            }), lambda result: any(candidate["runner_id"] == "file-runner" and candidate["available"]
                                   for candidate in result["candidates"]))
            source = api(address, CHAT, {"operation_id": "report", "text": case.ALBUM})["message_id"]
            [report] = wait_for(lambda: [m for m in api(address, CHAT)["messages"]
                                        if m.get("reply_to") == source and m.get("artifacts")], bool, timeout=25)
            originals = case.album_originals()
            files = report["artifacts"]
            assert [f["name"] for f in files] == [name for name, _ in originals]
            assert report["text"].strip() == case.ALBUM_REPORT.strip(), (
                len(report["text"]), report["text"][:120], report["text"][-120:],
            )
            ids = [f["id"] for f in files]
            for id, (_, data) in zip(ids, originals):
                assert api(address, f"/api/v1/artifacts/{id}") == data
            wait_for(lambda: media_requests(tg), lambda rows: len(rows) == 2, timeout=25)
            remotes = remote_messages(tg, originals)
            check_mappings(root, report["id"], ids, remotes)
            assert media_requests(tg) == [
                ("sendMediaGroup", [data for _, data in originals[:3]]),
                ("sendDocument", [originals[-1][1]]),
            ]
            with sqlite3.connect(root / "server.sqlite") as db:
                bodies = {provider for provider, in db.execute(
                    "SELECT provider_id FROM main_channel_map WHERE message=? AND artifact_id IS NULL", (report["id"],),
                )}
            chunks = [(m["message_id"], f["rich_message"]["markdown"]) for m, f in tg.sent[:]
                      if str(m["message_id"]) in bodies]
            assert len(chunks) >= 2 and all(mid < remotes[0]["message_id"] for mid, _ in chunks)
            displayed = "\n\n".join(text.strip() for _, text in chunks)
            assert [" ".join(block.split()) for block in displayed.split("\n\n")] == [
                " ".join(block.split()) for block in report["text"].strip().split("\n\n")
            ], [len(text) for _, text in chunks]
            report_album = next(fields for method, fields in tg.requests[:] if method == "sendMediaGroup")
            source_remote = next(m["message_id"] for m, f in tg.sent[:] if case.ALBUM in f.get("text", ""))
            assert json.loads(report_album["reply_parameters"])["message_id"] == source_remote


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for component in ("server", "cli", "runner"):
        parser.add_argument(component, type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    for exercise in (run_outbox, run_report):
        with TemporaryDirectory(prefix="tend-telegram-albums-") as directory, telegram() as tg:
            exercise(Path(directory), args, tg)
    print("PASS Telegram main Chat native albums, ordered originals, replies, full receipts, and restart/retry")


if __name__ == "__main__":
    main()
