"""Synthetic lark-cli with an idempotent provider-side send ledger."""
from datetime import datetime
import hashlib
import json
import os
import re
from pathlib import Path
import sqlite3
import sys
import time

from feishu_event_stream import consume

root = Path(__file__).resolve().parent
args = sys.argv[1:]
profile = args[-1]
assert args[-2] == "--profile" and profile in {"fixture-user", "fixture-groups", "fixture-source"} and not os.environ.get("TEND_TOKEN")
app = {"fixture-groups": "cli_newgroup", "fixture-source": "cli_source"}.get(profile, "cli_group")
args = args[:-2]
owner = {"fixture-groups": "ou_newowner", "fixture-source": "ou_source"}.get(profile, "ou_owner")
chats = {"oc_group", "oc_group2", "oc_group3"}

if args[:2] == ["event", "consume"]:
    consume(root, args, profile)
if (root / "lark-offline").exists():
    sys.exit("fixture Feishu is offline")



def emit(value):
    print(json.dumps(value))
    sys.exit(0)


def arg(flag):
    if flag not in args:
        return {}
    raw = args[args.index(flag) + 1]
    return json.load(sys.stdin) if raw == "-" else json.loads(raw)


def observe_poll(kind, value=None):
    if (root / "observe-polling").exists():
        with sqlite3.connect(root / "provider.sqlite", timeout=10) as trace:
            trace.execute("INSERT INTO poll_observations VALUES(?,?,?)",
                          (kind, value, time.monotonic()))


if args in (["whoami"], ["whoami", "--as", "user"]):
    observe_poll("whoami")
    available = not (root / "source-user-expired").exists()
    return_owner = "ou_unbound" if (root / "source-user-mismatch").exists() else owner
    emit({"brand": "feishu", "identity": "user", "available": available, "appId": app,
          "onBehalfOf": {"openId": return_owner}})
if args == ["whoami", "--as", "bot"]:
    quick = root / "quick-card-sent"
    if quick.exists() and time.time() - quick.stat().st_mtime < 0.6:
        (root / "quick-card-identity-retried").touch()
        sys.exit(1)
    effective = root / "lark-effective-app"
    emit({"brand": "feishu", "identity": "bot", "available": True,
          "appId": effective.read_text().strip() if effective.exists() else app})
if args[:3] == ["im", "images", "create"]:
    method, path, flags = "POST", "/open-apis/im/v1/images", args[3:]
else:
    _, method, path, *flags = args
identity = flags[flags.index("--as") + 1]
params, body = arg("--params"), arg("--data")
if method == "PUT" and path.startswith("/open-apis/im/v1/chats/"):
    chat = path.rsplit("/", 1)[1]
    if (root / f"hold-title-put-{chat}").exists():
        # Pause before the simulated provider receives the request.
        (root / f"title-put-ready-{chat}").touch()
        deadline = time.monotonic() + 22
        while not (root / f"release-title-put-{chat}").exists():
            assert time.monotonic() < deadline
            time.sleep(0.03)
        with sqlite3.connect(root / "server.sqlite") as ledger:
            aliases = ledger.execute(
                "SELECT state FROM issue_group_bindings WHERE chat_id=? AND review_url IS NOT NULL",
                (chat,)).fetchall()
        (root / f"review-aliases-at-title-put-{chat}").write_text(json.dumps(aliases))
db = sqlite3.connect(root / "provider.sqlite")
db.row_factory = sqlite3.Row
with db:
    db.execute("CREATE TABLE IF NOT EXISTS title_history(chat TEXT NOT NULL, method TEXT NOT NULL, name TEXT NOT NULL)")
    db.execute("INSERT INTO calls(method,path,identity) VALUES(?,?,?)", (method, path, identity))

realtime = (root / "realtime-group-mode").exists()
if realtime:
    chats.update({"oc_main", "oc_multi", "oc_rebind", "oc_external_topic", "oc_external_hidden"})
    chats.update(f"oc_group{row[0] + 1}" for row in db.execute("SELECT rowid FROM creations"))


def dm_raw(row):
    item = {"message_id":row["id"],"chat_id":row["chat"],"create_time":str(row["created"]),
            "parent_id":row["parent"],"msg_type":"text",
            "sender":{"sender_type":row["author_type"],"id_type":"open_id","id":row["author"]},
            "body":{"content":json.dumps({"text":row["text"]})}}
    item.update(message_fields(row["id"]))
    return item


def explicit_source_read():
    """Independent provider pages used only by the Owner read fixture."""
    if not (root / "open-feishu-reads").exists():
        return
    messages = "/open-apis/im/v1/messages"
    ids = params.get("message_ids", [])
    container = params.get("container_id")
    relevant = (
        (path == messages and container in {"oc_source", "oc_bot_visible", "oc_source_token",
                                           "oc_source_denied", "oc_source_failure", "oc_scope_missing",
                                           "omt_not_in_group", "omt_sparse", "omt_empty"})
        or (path == messages and container == "omt_denied" and identity == "user")
        or (identity == "bot" and path == messages + "/om_source_deleted")
        or (path == messages + "/mget" and ids and "card_msg_content_type" not in params)
        or (path == messages + "/search" and isinstance(params.get("page_size"), int))
    )
    if not relevant:
        return
    with (root / "explicit-source-calls.jsonl").open("a") as log:
        log.write(json.dumps([profile, identity, method, path, params, body]) + "\n")

    def reject(code):
        # Live lark-cli writes structured failures to stderr and exits nonzero.
        print(json.dumps({"ok": False, "identity": identity,
                          "error": {"code": code, "message": "fixture-provider-secret"}}), file=sys.stderr)
        sys.exit(1)

    if identity == "bot":
        if path == messages + "/om_source_deleted":
            reject(230110)
        if container != "oc_bot_visible":
            reject(230002)
    else:
        assert profile == "fixture-source"
        if container == "oc_source_token":
            reject(99991677)
        if container == "oc_source_denied":
            reject(99991679)
        if container == "oc_scope_missing":
            reject(230027)
        if container == "oc_source_failure":
            reject(230999)

    if path.endswith("/mget"):
        assert 1 <= len(ids) <= 20 and params["with_sender_name"]
        items = [source_raw(row) for mid in reversed(ids)
                 if (row := db.execute("SELECT * FROM messages WHERE id=?", (mid,)).fetchone())]
    elif path.endswith("/search"):
        assert identity == "user"
        filters = body["filter"]
        ts = filters.get("time_range", {})
        start, end = [int(datetime.fromisoformat(ts[k]).timestamp()) * 1000 if k in ts else default
                      for k, default in [("start_time", 0), ("end_time", 2**63 - 1)]]
        rows = db.execute("SELECT * FROM messages WHERE created>=? AND created<? ORDER BY created DESC",
                          (start, end))
        items = [{"meta_data": {"message_id": row["id"], "chat_id": row["chat"]}}
                 for row in rows if body["query"] in row["text"]
                 and ("chat_ids" not in filters or row["chat"] in filters["chat_ids"])]
    elif container == "omt_denied":
        assert params["container_id_type"] == "thread" and params["with_sender_name"]
        items = [{"message_id": "om_bound_fallback", "chat_id": "oc_group", "thread_id": container,
                  "msg_type": "text", "body": {"content": '{"text":"Visible to the user only."}'}}]
    elif container in {"omt_sparse", "omt_empty"}:
        assert params["container_id_type"] == "thread" and params["with_sender_name"]
        items = [] if container == "omt_empty" else [
            {"message_id": "om_sparse_chat", "chat_id": "oc_source"},
            {"message_id": "om_sparse_missing"},
            {"message_id": "om_sparse_null", "chat_id": None},
        ]
    else:
        if identity == "user":
            assert params["with_sender_name"]
        thread = params["container_id_type"] == "thread"
        assert thread == (container == "omt_not_in_group")
        rows = db.execute("SELECT * FROM messages WHERE chat=? AND created>=? AND created<? ORDER BY created DESC",
                          ("oc_source" if thread else container, int(params.get("start_time", 0)) * 1000,
                           int(params["end_time"]) * 1000 if "end_time" in params else 2**63 - 1))
        items = [source_raw(row) for row in rows]
        if thread:
            items = [item for item in items if item.get("thread_id") == container]
        if params["sort_type"] == "ByCreateTimeAsc":
            items.reverse()
    size = int(params.get("page_size", 50))
    offset = int(params.get("page_token", "fixture-0").removeprefix("fixture-"))
    more = offset + size < len(items)
    emit({"ok": True, "identity": identity,
          "data": {"has_more": more, "items": items[offset:offset + size],
                   "page_token": f"fixture-{offset + size}" if more else None}})


def source_raw(row):
    item = dm_raw(row)
    item["sender"]["sender_name"] = row["name"]
    if row["parent"]:
        item["root_id"] = row["parent"]
    if row["id"] == "om_source_root":
        item["msg_type"] = "interactive"
        item["body"]["content"] = '{"title":"Deployment card","elements":[]}'
    return item


def render_post(content):
    post = content["zh_cn"]
    assert isinstance(post["title"], str)
    rendered = [post["title"]]
    for [node] in post["content"]:
        assert node["tag"] in {"text", "a", "md", "code_block"}
        if node["tag"] == "text":
            assert node == {"tag": "text", "text": node["text"], "un_escape": False}
        elif node["tag"] == "a":
            assert node["href"] == node["text"] or (node["text"].endswith("查看原记录") and "?delivery=" in node["href"])
        rendered.append(node["text"])
    return "\n".join(rendered)


def message_fields(mid):
    extra = db.execute("SELECT fields FROM message_meta WHERE id=?", (mid,)).fetchone()
    return json.loads(extra[0]) if extra else {}


def history_rows(params):
    # Chat history includes quote replies and thread roots, not thread replies.
    container = params["container_id"]
    thread = "json_extract(meta.fields,'$.thread_id')"
    query = "SELECT m.* FROM messages m LEFT JOIN message_meta meta ON m.id=meta.id WHERE "
    if params["container_id_type"] == "thread":
        return db.execute(query + f"{thread}=? ORDER BY m.created,m.id", (container,)).fetchall()
    end = int(params["end_time"]) if "end_time" in params else int(time.time()) + 1
    return db.execute(query + f"m.chat=? AND (m.parent IS NULL OR {thread} IS NULL) "
                      "AND m.created>=? AND m.created<? ORDER BY m.created,m.id",
                      (container, int(params["start_time"]) * 1000, end * 1000)).fetchall()


explicit_source_read()
review = root / "review-members.json"
if review.exists():
    members = json.loads(review.read_text())
    chats.update(members)
if path == "/open-apis/im/v1/images":
    assert identity == "bot" and body == {"image_type": "avatar"}
    assert flags[flags.index("--file") + 1] == "image=-"
    assert hashlib.sha256(sys.stdin.buffer.read()).hexdigest() == "ab63e5fd37f5ea0f0ed7000194b4d63eca2bc9e6bd8bdb206344c2e1c38b0177"
    if (root / "upload-unavailable").exists():
        sys.exit(1)
    count = db.execute("SELECT count(*) FROM calls WHERE path=?", (path,)).fetchone()[0]
    data = {"image_key": f"img_avatar_{count}"}
elif path == "/open-apis/im/v1/chats" and method == "POST":
    assert identity == "bot" and params["user_id_type"] == "open_id" and params["set_bot_manager"]
    assert body["owner_id"] == owner and body["chat_type"] == "private" and body["chat_mode"] == "group"
    assert re.match(r"^(?:✓ |× |🔴 |⏸ )?#[1-9][0-9]* .+ · Tend$", body["name"]) and len(body["name"]) <= 60
    if (root / "hold-group-create").exists():
        sys.exit(1)
    with db:
        db.execute("INSERT OR IGNORE INTO creations VALUES(?,?,?,?)",
                   (params["uuid"], body["owner_id"], body["chat_type"], body.get("avatar")))
    rowid = db.execute("SELECT rowid FROM creations WHERE key=?", (params["uuid"],)).fetchone()[0]
    created_chat = f"oc_group{rowid + 1}"
    with db:
        db.execute("INSERT INTO title_history SELECT ?,?,? WHERE NOT EXISTS(SELECT 1 FROM title_history WHERE chat=? AND method=?)",
                   (created_chat, method, body["name"], created_chat, method))
    if (root / "lose-create-receipt").exists():
        (root / "lose-create-receipt").unlink()
        sys.exit(1)
    if (root / "hold-create-receipt").exists():
        sys.exit(1)
    if (root / "delay-group-create-receipt").exists():
        (root / "group-create-receipt-waiting").touch()
        deadline = time.monotonic() + 10
        while not (root / "release-group-create-receipt").exists():
            assert time.monotonic() < deadline
            time.sleep(0.025)
    data = {"chat_id": created_chat}
elif path.rsplit("/", 1)[0] == "/open-apis/im/v1/chats" and method == "PUT":
    chat = path.rsplit("/", 1)[1]
    assert identity == "bot" and body.keys() == {"name"}
    assert len(body["name"]) <= 60
    hold = root / f"hold-title-after-loss-{chat}"
    applied = root / f"title-loss-applied-{chat}"
    if hold.exists() and applied.exists():
        sys.exit(1)
    # Record even an invalid attempt. The integration test asserts no calls
    # addressed to the manually attached, external, or review rooms.
    with db:
        db.execute("INSERT INTO title_history VALUES(?,?,?)", (chat, method, body["name"]))
    lost = root / f"lose-title-receipt-{chat}"
    if body["name"].startswith("✓ ") and lost.exists():
        lost.unlink()
        applied.touch()
        sys.exit(1)
    data = {}
elif path.rsplit("/", 1)[0] == "/open-apis/im/v1/chats" and path.rsplit("/", 1)[1] in chats:
    assert method == "GET"
    chat = path.rsplit("/", 1)[1]
    if realtime and chat == "oc_main":
        assert identity == "bot"
        mode = "group" if (root / "lark-p2p-is-group").exists() else "p2p"
        emit({"identity": identity, "ok": True, "data": {"chat_mode":mode}})
    assert identity == "user"
    if (root / f"hold-title-after-loss-{chat}").exists() and (root / f"title-loss-applied-{chat}").exists():
        sys.exit(1)
    data = {"chat_mode": "group", "chat_type": "private"}
    record = db.execute("SELECT name FROM title_history WHERE chat=? ORDER BY rowid DESC LIMIT 1",
                        (chat,)).fetchone()
    if record:
        data["name"] = record["name"]
    if realtime:
        data["user_count"] = 2 if chat in {"oc_multi", "oc_rebind"} else 1
    if (root / "group-counts.json").exists():
        counts = json.loads((root / "group-counts.json").read_text())
        if counts is None:
            sys.exit(1)
        data.update(counts)
    gate = root / f"hold-count-{chat}"
    if gate.exists():
        gate.unlink()
        (root / f"count-in-flight-{chat}").touch()
        deadline = time.monotonic() + 10
        while not (root / f"release-count-{chat}").exists():
            assert time.monotonic() < deadline
            time.sleep(0.03)
elif path == "/open-apis/bot/v3/info":
    assert identity == "bot" and method == "GET"
    hold = root / "hold-live-bot-info"
    if hold.exists():
        with (root / "live-bot-info-in-flight").open("a") as started:
            print(os.getpid(), file=started)
        deadline = time.monotonic() + 2
        while hold.exists() and time.monotonic() < deadline:
            time.sleep(0.025)
    if (root / "bot-info-offline").exists():
        sys.exit(1)
    data = {} if (root / "bot-info-missing").exists() else {"open_id": "ou_tend"}
elif path == "/open-apis/im/v1/chat_p2p/batch_query" and realtime:
    assert identity == "user" and method == "POST"
    assert body == {"chatter_ids":["ou_tend"]} and params == {"chatter_id_type":"open_id"}
    if (root / "delay-entry-dm-resolution").exists():
        time.sleep(2.5)
    data = {"p2p_chats":[{"chat_id":"oc_main","chatter_id":"ou_tend"}]}
elif path.endswith("/members/is_in_chat"):
    assert any(path.startswith(f"/open-apis/im/v1/chats/{chat}/") for chat in chats) and method == "GET"
    chat = path.split("/")[-3]
    data = {"is_in_chat": identity == "user" or not review.exists() or members.get(chat, "joined") == "joined"}
elif path.endswith("/members") and method == "POST":
    chat = path.split("/")[-2]
    assert identity == "user" and body == {"id_list": [app]} and params["member_id_type"] == "app_id"
    if members[chat] == "denied":
        print(json.dumps({"identity": "user", "ok": False, "error": {"code": 232006}}), file=sys.stderr)
        sys.exit(1)
    if members[chat] == "approval":
        data = {"pending_approval_id_list": [app]}
    else:
        members[chat] = "joined"
        review.write_text(json.dumps(members))
        data = {}
elif path.endswith("/put_top_notice"):
    assert any(path.startswith(f"/open-apis/im/v1/chats/{chat}/") for chat in chats) and identity == "bot" and method == "POST"
    with db:
        db.execute("CREATE TABLE IF NOT EXISTS navigation_pins(message_id TEXT NOT NULL)")
        db.execute("INSERT INTO navigation_pins VALUES(?)", (body["chat_top_notice"][0]["message_id"],))
    data = {}
elif method == "POST" and path.endswith("/messages/search"):
    assert identity == "user"
    filters = body["filter"]
    if filters.get("is_at_me"):
        items = []
    else:
        [chat] = filters["chat_ids"]
        observe_poll("search", chat)
        assert chat in chats
        window = filters["time_range"]
        start, end = [int(datetime.fromisoformat(window[key].replace("Z", "+00:00")).timestamp()) * 1000
                      for key in ("start_time", "end_time")]
        items = [{"meta_data": {"message_id": row[0], "chat_id": chat}} for row in db.execute(
            "SELECT m.id FROM messages m LEFT JOIN message_meta f ON f.id=m.id WHERE m.chat=? "
            "AND (m.author_type='user' OR (m.parent IS NOT NULL AND json_extract(f.fields,'$.thread_id') IS NOT NULL)) "
            "AND m.created>=? AND m.created<? ORDER BY m.created DESC",
            (chat, start, end))]
    data = {"has_more": False, "items": items}
elif re.fullmatch(r"/open-apis/im/v1/messages/om_[^/]+/reactions(?:/[^/]+)?", path):
    assert identity == "bot"
    target = path.split("/")[5]
    if realtime:
        with db:
            db.execute("INSERT INTO reaction_calls VALUES(?,?,?,?)", (method, target, path, json.dumps(params)))
        if method == "GET":
            if (root / f"hold-reaction-receipt-{target}").exists():
                # The POST ran but both receipt and read-back are briefly unavailable.
                if db.execute("SELECT id FROM reactions WHERE target=?", (target,)).fetchone():
                    sys.exit(1)
            if params.get("page_token") is None:
                data = {"items":[{"operator":{"operator_type":"app","operator_id":"cli_other"},
                    "reaction_id":"other", "reaction_type":{"emoji_type":"OnIt"}}],
                    "has_more":True,"page_token":"own"}
            else:
                assert params["page_token"] == "own"
                data = {"items":[{"operator":{"operator_type":"app","operator_id":app},
                    "reaction_id":row[0], "reaction_type":{"emoji_type":"OnIt"}}
                    for row in db.execute("SELECT id FROM reactions WHERE target=?",(target,))],
                    "has_more":False}
        elif method == "POST":
            assert body == {"reaction_type":{"emoji_type":"OnIt"}}
            rid = f"reaction_{target}"
            with db:
                db.execute("INSERT INTO reactions VALUES(?,?)",(target,rid))
            marker = root / "lose-add-reaction"
            if (root / f"hold-reaction-receipt-{target}").exists():
                sys.exit(1)
            if marker.exists():
                marker.unlink()
                sys.exit(1)
            data = {"reaction_id":rid}
        else:
            assert method == "DELETE"
            with db:
                assert db.execute("DELETE FROM reactions WHERE target=? AND id=?",
                                  (target,path.split("/")[-1])).rowcount == 1
            marker = root / "lose-remove-reaction"
            if marker.exists():
                marker.unlink()
                sys.exit(1)
            data = {}
    else:
        data = {"items":[], "has_more":False} if method == "GET" else {}
elif method == "PUT" and path.startswith("/open-apis/im/v1/messages/om_"):
    assert identity == "bot"
    mid = path.split("/")[-1]
    content = json.loads(body["content"])
    text = render_post(content) if body["msg_type"] == "post" else content["text"]
    if (root / f"fail-progress-edit-{mid}").exists() and "TG ORDERED FINAL" in text:
        (root / f"progress-edit-rejected-{mid}").touch()
        print(json.dumps({"identity":identity,"ok":False,"error":{"code":230001}}), file=sys.stderr)
        sys.exit(1)
    denied = root / "deny-navigation-edit"
    if denied.exists() and mid == denied.read_text():
        (root / f"progress-edit-denied-{mid}").touch()
        print(json.dumps({"identity":identity,"ok":False,"error":{"code":230075}}), file=sys.stderr)
        sys.exit(1)
    limited = root / f"limit-progress-edits-{mid}"
    if limited.exists():
        (root / f"progress-edit-denied-{mid}").touch()
        print(json.dumps({"identity":identity,"ok":False,"error":{"code":230072}}), file=sys.stderr)
        sys.exit(1)
    marker = root / "delete-progress-before-final"
    removed = root / f"remove-progress-{mid}"
    if realtime and body["msg_type"] == "post" and (removed.exists() or ("RT FINAL" in text and marker.exists())):
        code = int(removed.read_text()) if removed.exists() else 230110
        if not removed.exists():
            marker.unlink()
        with db:
            db.execute("DELETE FROM messages WHERE id=?", (mid,))
            db.execute("DELETE FROM posts WHERE id=?", (mid,))
        print(json.dumps({"identity":identity,"ok":False,"error":{"code":code}}), file=sys.stderr)
        sys.exit(1)
    with db:
        changed = db.execute("UPDATE messages SET text=? WHERE id=? AND author_type='app'", (text, mid)).rowcount
        if body["msg_type"] == "post":
            assert db.execute("UPDATE posts SET content=? WHERE id=?", (body["content"],mid)).rowcount == 1
            db.execute("INSERT INTO post_edits VALUES(?,?,?)",(mid,text,time.monotonic()))
    assert changed == 1
    lost = root / f"lose-progress-edit-receipt-{mid}"
    if lost.exists() and "TG ORDERED FINAL" in text:
        lost.unlink()
        sys.exit(1)
    data = {"message_id": mid}
elif method == "POST" and (path.endswith("/messages") or path.endswith("/reply")):
    parent = path.split("/")[-2] if path.endswith("/reply") else None
    if parent:
        chat, parent_parent = db.execute("SELECT chat,parent FROM messages WHERE id=?", (parent,)).fetchone()
        assert "receive_id" not in body and params == {}
        flag = body.get("reply_in_thread")
        assert flag is None or isinstance(flag, bool)
    else:
        chat = body["receive_id"]
        if realtime and params.get("receive_id_type") == "open_id":
            assert chat == owner
            chat = "oc_main"
    assert identity == "bot" and chat in chats
    content = json.loads(body["content"])
    if body["msg_type"] == "post":
        text = render_post(content)
        assert len(json.dumps(body, ensure_ascii=False).encode("utf-8")) < 30_000
    elif realtime and body["msg_type"] == "interactive":
        assert chat == "oc_main"
        text = json.dumps(content, ensure_ascii=False)
    else:
        assert body["msg_type"] == "text"
        text = content["text"]
    key = body["uuid"]
    mid = "om_" + key
    if (root / "report-case.json").exists() and text.startswith("交付报告"):
        assert body["msg_type"] == "post" and 0 < len(key) <= 50
        assert len(args[args.index("--data") + 1].encode("utf-8")) < 30_000
    if parent == "om_revoked":
        with db:
            db.execute("INSERT INTO attempts VALUES(?,?)", (key, text))
        sys.exit(1)
    if realtime and body["msg_type"] == "interactive":
        if (root / "entry-denied").exists():
            (root / "entry-denied-seen").touch()
            print(json.dumps({"identity":identity,"ok":False,"error":{"code":230013}}), file=sys.stderr)
            sys.exit(1)
        if any((root / f"entry-offline-{n}").exists() for n in re.findall(r"\*\*Issue #([0-9]+)\*\*", text)):
            (root / "entry-offline-seen").touch()
            sys.exit(1)
    if realtime and text.startswith("交付报告") and (root / "hold-report-parts").exists():
        (root / "report-part-attempted").touch()
        sys.exit(1)
    with db:
        db.execute("INSERT INTO attempts VALUES(?,?)", (key, text))
        if parent:
            db.execute("INSERT INTO reply_attempts VALUES(?,?)", (mid, flag))
        inserted = db.execute("INSERT OR IGNORE INTO messages VALUES(?,?,?,?,?,?,?,?)",
                              (mid, int(time.time() * 1000), "app", app, "Tend", text, parent, chat)).rowcount
        if inserted and parent:
            fields = message_fields(parent)
            thread = fields.get("thread_id")
            root_id = fields.get("root_id") or parent_parent or parent
            if not thread and flag is True:
                thread, root_id = f"omt_{parent}", parent
                db.execute("INSERT INTO message_meta VALUES(?,json_object('thread_id',?)) "
                           "ON CONFLICT(id) DO UPDATE SET fields=json_patch(fields,excluded.fields)", (parent, thread))
            db.execute("INSERT INTO message_meta VALUES(?,?)", (mid, json.dumps({"root_id":root_id, "thread_id":thread})))
            db.execute("INSERT INTO reply_requests VALUES(?,?)", (mid, flag))
        assert tuple(db.execute("SELECT text,chat FROM messages WHERE id=?", (mid,)).fetchone()) == (text, chat)
        if body["msg_type"] == "post":
            db.execute("INSERT OR IGNORE INTO posts VALUES(?,?)", (mid, body["content"]))
            assert db.execute("SELECT content FROM posts WHERE id=?", (mid,)).fetchone()[0] == body["content"]
        first = db.execute("SELECT count(*) FROM attempts WHERE key=?", (key,)).fetchone()[0] == 1
    if realtime and body["msg_type"] == "interactive" and (root / "hold-entry-receipt").exists():
        sys.exit(1)
    if realtime and text.startswith("⏳ 正在处理"):
        if (root / "hold-progress-receipt").exists():
            release = False
            if (root / "release-progress-at-stop").exists():
                with sqlite3.connect(root / "server.sqlite") as ledger:
                    phase = ledger.execute("""SELECT r.observation->>'$.phase.state' FROM issue_group_progress p
                          JOIN task_runs r ON r.id=p.run_id JOIN issue_group_bindings b ON b.id=p.binding
                          WHERE b.chat_id=? ORDER BY p.rowid DESC LIMIT 1""", (chat,)).fetchone()
                release = phase == ("stopped",)
            if not release:
                sys.exit(1)
        if first and (root / "lose-progress-receipt").exists():
            (root / "lose-progress-receipt").unlink(missing_ok=True)
            sys.exit(1)
    lose_report = root / "lose-report-receipt"
    lose_part = root / "lose-report-part"
    if lose_part.exists() and re.match(r"^交付报告 · [^ ]+ · 正文 " + re.escape(lose_part.read_text()) + r"/", text):
        lose_part.unlink()
        lost_report = True
    else:
        lost_report = lose_report.exists() and text.startswith(lose_report.read_text())
    if first and (text == "DISCUSSION-ANSWER" or "review report A" in text or "OWNER-ANSWER" in text or text.startswith("已关联 PR / MR\n")
                  or lost_report):
        # Feishu accepted the message before the CLI lost its reply.
        if lost_report:
            lose_report.unlink(missing_ok=True)
        quote = root / "quote-lost-report"
        if lost_report and quote.exists():
            quote.unlink()
            first_part = text.split(" · 正文 ", 1)[0] + " · 正文 1/"
            [first_id] = db.execute("SELECT id FROM messages WHERE chat=? AND instr(text,?)=1",
                                    (chat, first_part)).fetchone()
            received = int(time.time()) * 1000 - 2
            with db:
                db.executemany("INSERT INTO messages VALUES(?,?,'user','ou_colleague','Ada',?,?,?)", [
                    ("om_quote_part_1", received, "Quote confirmed report part", first_id, chat),
                    ("om_quote_part_2", received + 1, "Quote unconfirmed report part", mid, chat),
                ])
        sys.exit(4)
    created, = db.execute("SELECT created FROM messages WHERE id=?", (mid,)).fetchone()
    data = {"message_id": mid, "thread_id": message_fields(mid).get("thread_id"), "create_time": str(created)}
elif realtime and method == "GET" and identity == "user" and "/resources/" in path:
    assert profile == "fixture-user" and params == {"type": "image"}
    _, mid, _, key = path.rsplit("/", 3)
    source = root / f"original-resource-{mid}-{key}"
    if not source.exists():
        sys.exit(1)
    # The real CLI streams the resource to the output file, not a JSON envelope.
    Path(flags[flags.index("--output") + 1]).write_bytes(source.read_bytes())
    sys.exit(0)
elif realtime and method == "GET" and identity == "bot" and "/resources/" in path:
    Path(flags[flags.index("--output") + 1]).write_bytes((root / path.rsplit("/", 1)[-1]).read_bytes())
    data = {}
elif method == "GET" and identity == "bot" and path.startswith("/open-apis/im/v1/messages/om_"):
    mid = path.split("/")[-1]
    if (root / f"hold-location-{mid}").exists():
        (root / f"location-reading-{mid}").touch()
        until = time.monotonic() + 5
        while not (root / f"release-location-{mid}").exists():
            assert time.monotonic() < until
            time.sleep(.01)
        (root / f"location-released-{mid}").touch()
    if (root / f"hide-location-{mid}").exists() or (root / f"lark-detail-offline-{mid}").exists():
        sys.exit(1)
    row = db.execute("SELECT * FROM messages WHERE id=?", (mid,)).fetchone()
    if row is None:
        sys.exit(1)
    item = dm_raw(row)
    if content := db.execute("SELECT content FROM posts WHERE id=?", (mid,)).fetchone():
        item.update(msg_type="post", body={"content": content["content"]})
    bundle = root / f"message-detail-{mid}.json"
    data = json.loads(bundle.read_text()) if bundle.exists() else {"items": [item]}
elif method == "GET" and path == "/open-apis/im/v1/messages" and identity == "bot":
    if (root / "hold-dm-history").exists() and params.get("container_id") == "oc_main" and "start_time" in params:
        sys.exit(1)
    with (root / "bot-history-requests").open("a") as log:
        log.write(json.dumps(params) + "\n")
    container = params["container_id"]
    if realtime and params.get("card_msg_content_type") == "raw_card_content":
        if params["container_id_type"] == "chat" and (root / f"slow-bot-history-{container}").exists():
            time.sleep(5)
        if container == "oc_main" and (root / "slow-entry-pagination").exists():
            offset = int(params.get("page_token", "0"))
            with (root / "entry-page-calls").open("a") as log:
                log.write(json.dumps([offset, params["start_time"], params["end_time"]]) + "\n")
            time.sleep(1.7)
            rows = db.execute("""SELECT id FROM messages WHERE chat='oc_main' AND author_type='user'
                   AND created>=? AND created<? ORDER BY created,id LIMIT 51 OFFSET ?""",
                   (int(params["start_time"])*1000, int(params["end_time"])*1000, offset)).fetchall()
            emit({"identity":identity,"ok":True,"data":{
                "has_more": len(rows)>50, "page_token":str(offset+50) if len(rows)>50 else None,
                "items":[{"message_id":r[0],"chat_id":container,"msg_type":"text",
                          "sender":{"sender_type":"user","id":owner},"body":{"content":"{}"}} for r in rows[:50]]}})
        if (root / "hold-recovery-history").exists():
            sys.exit(1)
        rows = history_rows(params)
        items = []
        for row in rows:
            post = db.execute("SELECT content FROM posts WHERE id=?", (row["id"],)).fetchone()
            content = post[0] if post else row["text"]
            if post or (row["chat"] == "oc_main" and row["author_type"] == "app" and '"elements"' in content):
                items.append({"message_id":row["id"],"chat_id":row["chat"],"create_time":str(row["created"]),
                              "msg_type":"post" if post else "interactive",
                              "sender":{"sender_type":row["author_type"],"id":row["author"]},"body":{"content":content}})
        emit({"identity":identity,"ok":True,"data":{"has_more":False,"items":items}})
    if realtime and container == "oc_main":
        rows = db.execute("SELECT * FROM messages WHERE chat=? AND author_type='user' AND created>=? AND created<? ORDER BY created",
                          (container, int(params["start_time"]) * 1000, int(params["end_time"]) * 1000))
        emit({"identity":identity,"ok":True,"data":{"has_more":False,"items":[
            dm_raw(r) for r in rows]}})
    assert "start_time" not in params and "end_time" not in params
    if container == "omt_denied":
        sys.exit(1)
    if container.startswith("oc_review"):
        assert params["container_id_type"] == "chat"
        rows = db.execute("SELECT * FROM messages WHERE chat=? ORDER BY created DESC", (container,))
        data = {"has_more": False, "items": [dm_raw(row) for row in rows]}
    elif container == "omt_prior":
        assert params["container_id_type"] == "thread"
        data = {"has_more": False, "items": [{"message_id": "om_reply", "parent_id": "om_root",
                "sender":{"id":"ou_other"}, "body":{"content":"Only change the fixture parser."}}]}
    else:
        assert container == "oc_group" and params["container_id_type"] == "chat"
        if params.get("page_token") in {"older", "external-token"}:
            data = {"has_more": False, "items": [{"message_id": "om_prejoin", "sender":{"id":"ou_historic"}, "body":{"content":"exact second-page evidence"}}]}
        else:
            data = {"has_more": True, "page_token": "older", "items": [
                {"message_id": "om_root", "thread_id": "omt_prior", "sender": {"id": "ou_other"}},
                {"message_id": "om_limited", "thread_id": "omt_denied"},
                *({"message_id": f"om_filler_{n}", "body":{"content": ("数据" * 50000 if n == 0 else "x" * 500)}} for n in range(8))]}
elif method == "GET" and path in ("/open-apis/im/v1/messages", "/open-apis/im/v1/messages/mget"):
    assert identity == "user"
    if path.endswith("/mget") and (root / "forward-originals").exists():
        assert profile == "fixture-user" and params["with_sender_name"]
        [mid] = params["message_ids"]
        with (root / "forward-original-lookups").open("a") as log:
            log.write(mid + "\n")
        original = root / f"original-message-{mid}.json"
        if not original.exists():
            sys.exit(1)
        emit({"ok": True, "identity": identity, "data": {"items": json.loads(original.read_text())}})
    if path.endswith("mget"):
        assert params["card_msg_content_type"] == "raw_card_content"
        ids = params["message_ids"]
        for mid in ids:
            observe_poll("mget", mid)
        for mid in ids:
            hold = root / f"hold-navigation-read-{mid}"
            if hold.exists():
                (root / f"navigation-reading-{mid}").write_text(str(time.monotonic()))
                until = time.monotonic() + 8
                while hold.exists() and time.monotonic() < until:
                    time.sleep(.01)
        rows = [row for i in ids if (row := db.execute("SELECT * FROM messages WHERE id=?", (i,)).fetchone()) is not None]
    else:
        chat = params["container_id"]
        observe_poll("history", chat)
        assert chat in chats and params["container_id_type"] == "chat" and params["with_sender_name"]
        if realtime and (root / "slow-history").exists():
            (root / "history-reading").touch()
            time.sleep(8)
        rows = history_rows(params)
    items = []
    for row in rows:
        post = db.execute("SELECT content FROM posts WHERE id=?", (row["id"],)).fetchone()
        item = {"message_id": row["id"], "chat_id": row["chat"], "create_time": str(row["created"]),
                "msg_type": "post" if post else "text",
                "sender": {"sender_type": row["author_type"], "id": row["author"],
                "id_type": "app_id" if row["author_type"] == "app" else "open_id", "sender_name": row["name"]},
                "body": {"content": post[0] if post else json.dumps({"text": row["text"]})}}
        if row["parent"]:
            item.update(parent_id=row["parent"], root_id=row["parent"])
        item.update(message_fields(row["id"]))
        items.append(item)
    data = {"has_more": False, "items": items}
else:
    raise AssertionError(args)
emit({"ok": True, "identity": identity, "data": data})
