"""Isolated main Chat validators, compressed assets and optional Chromium comparison."""
import argparse
from contextlib import contextmanager
import gzip
import http.client
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from chat import server

WEB = Path(__file__).resolve().parents[2] / "web"
MESSAGES = "/api/v1/chats/main/messages"
TOKEN = "main-chat-web-fixture"
RECEIPT_ERROR = "已记录的回执：上次读取暂时失败"


def seed(root):
    topics = ["整理进度与交付清单", "核对发布范围", "对照终端与浏览器的结果", "记录下一步验证", "复查手机上的阅读体验"]
    detail = [
        "已经在隔离环境里对照了两个版本，消息编号和原始附件链接保持一致。对于还在处理的事项，保留原位置，并在下次刷新后显示最新回执。",
        "建议先从手机回看这段记录。阅读时不会抢焦点，引用仍然能定位到对应的原消息。编辑区里的草稿和选区不会因为查看历史消失。",
        "下一步核对弱网打开页面、再次进入和后台恢复。用同一份消息和相同带宽记录传输量，避免把样本差异当成性能改善。",
        "验证只使用示例数据。保留最少的界面变动，桌面仍然使用完整的输入区。",
    ]
    with sqlite3.connect(root / "server.sqlite") as db:
        db.execute("PRAGMA foreign_keys=ON")
        for index in range(1, 61):
            user = index % 2 == 1
            heading = topics[(index // 2) % len(topics)]
            body = (f"请{heading}。这次先核对已经保存的记录，不改变其它入口。能复现的细节写进交付说明，暂未验证的部分单独注明。\n\n"
                    + " ".join(detail[(index + i) % len(detail)] for i in range(5))
                    if user else f"**{heading}**\n\n" + "\n\n".join(detail))
            reply = "fixture-58" if index == 60 else (f"fixture-{index - 1}" if not user else None)
            db.execute("INSERT INTO chat_messages(seq,id,chat_id,text,created_at,reply_to) VALUES(?,?,'main',?,?,?)",
                       (index, f"fixture-{index}", body, 1796091300 + index * 45, reply))
            if user:
                failed = index == 59
                db.execute("INSERT INTO router_inputs(chat_id,message_seq,outcome,error) VALUES('main',?,?,?)",
                           (index, "failed" if failed else "completed", RECEIPT_ERROR if failed else None))
        db.executescript("""
            INSERT INTO issues(id,source_seq,title,objective) VALUES('fixture-owner',57,'Fixture','');
            INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                VALUES('fixture-task','fixture-owner','fixture','accepted','[]','[]');
            INSERT INTO runners(id,host_id,profile,last_seen) VALUES('fixture-runner','fixture','{}',0);
            INSERT INTO runner_operations(id,runner_id,operation) VALUES('fixture-attention','fixture-runner','{}');
            INSERT INTO attentions(id,issue_id,task_id,source_seq,request,question_seq)
                VALUES('fixture-attention','fixture-owner','fixture-task',57,'{"question":"是否继续？"}',58);
        """)


def get(address, path, headers=None, method="GET"):
    with_connection = http.client.HTTPConnection(address, timeout=8)
    try:
        with_connection.request(method, path, headers=headers or {})
        reply = with_connection.getresponse()
        return reply.status, dict((key.lower(), value) for key, value in reply.getheaders()), reply.read()
    finally:
        with_connection.close()


def assert_http(address, root, dist):
    asset_dir = dist / "assets"
    name = next(asset_dir.glob("index-*.js")).name
    path = f"/assets/{name}"
    plain = (asset_dir / name).read_bytes()
    gzip_bytes = (asset_dir / f"{name}.gzip").read_bytes()
    br = (asset_dir / f"{name}.br").read_bytes()
    html = get(address, "/")
    assert html[0] == 200 and html[1]["cache-control"] == "no-store"
    status, headers, data = get(address, path)
    assert status == 200 and data == plain and "content-encoding" not in headers
    assert headers["vary"] == "Accept-Encoding" and "immutable" in headers["cache-control"]
    identity_tag = headers["etag"]
    request_br = {"Accept-Encoding": "gzip, br"}
    status, headers, data = get(address, path, {**request_br, "If-None-Match": identity_tag})
    assert status == 200 and headers["content-encoding"] == "br" and data == br
    br_tag = headers["etag"]
    assert br_tag != identity_tag
    status, headers, data = get(address, path, {**request_br, "If-None-Match": f'"unused", {br_tag}'})
    assert status == 304 and not data and headers["etag"] == br_tag and headers["vary"] == "Accept-Encoding"
    status, headers, data = get(address, path, request_br, method="HEAD")
    assert status == 200 and not data and headers["content-encoding"] == "br"
    assert int(headers["content-length"]) == len(br)
    for encodings in ("GZip;q=1, br;q=0", "gzip;q=0.75, br;q=0.5", "*;q=0, gzip"):
        status, headers, data = get(address, path, {"Accept-Encoding": encodings})
        assert status == 200 and headers["content-encoding"] == "gzip" and data == gzip_bytes
        assert gzip.decompress(data) == plain
    for encodings in ("gzip;q=0, br;q=0", "br;q=0.5, identity;q=0.9", "zstd"):
        status, headers, data = get(address, path, {"Accept-Encoding": encodings})
        assert status == 200 and "content-encoding" not in headers and data == plain
    assert get(address, path, {"Accept-Encoding": "*;q=0"})[0] == 406
    assert get(address, path + ".br")[0] != 200
    if (asset_dir / "unhashed.js").exists():
        assert get(address, "/assets/unhashed.js")[1]["cache-control"] == "no-store"
        assert get(address, "/assets/chunk-abcdefgh.js", request_br)[1].get("content-encoding") is None

    auth = {"Authorization": f"Bearer {TOKEN}"}
    status, headers, data = get(address, MESSAGES, auth)
    assert status == 200 and headers["cache-control"] == "no-store"
    before = json.loads(data)
    assert len(before["messages"]) == 50
    tag = headers["etag"]
    status, headers, data = get(address, MESSAGES, {**auth, "If-None-Match": f"W/{tag}"})
    assert status == 304 and not data and headers["etag"] == tag and headers["cache-control"] == "no-store"
    assert get(address, MESSAGES, {"If-None-Match": tag})[0] == 401
    status, headers, _ = get(address, f"{MESSAGES}?before=11", {**auth, "If-None-Match": "*"})
    assert status == 200 and "etag" not in headers
    with sqlite3.connect(root / "server.sqlite") as db:
        db.execute("UPDATE router_inputs SET outcome='completed', error=NULL WHERE message_seq=59")
    status, headers, data = get(address, MESSAGES, {**auth, "If-None-Match": tag})
    assert status == 200 and headers["etag"] != tag
    after = json.loads(data)
    assert [row["id"] for row in before["messages"]] == [row["id"] for row in after["messages"]]
    assert after["messages"][-2]["router_state"] == "completed"
    with sqlite3.connect(root / "server.sqlite") as db:
        db.execute("UPDATE router_inputs SET outcome='failed', error=? WHERE message_seq=59", (RECEIPT_ERROR,))
    print("PASS main Chat no-store, authorization, unchanged/changed representations and static encoding/cache negotiation", flush=True)


@contextmanager
def instance(binary, dist, root, *, legacy=False):
    root.mkdir()
    env = {**os.environ, "TEND_TOKEN": TOKEN, "CODEX_HOME": str(root / "codex"), "PYTHONDONTWRITEBYTECODE": "1"}
    with server(binary, root, env, web_dir=dist, legacy_server=legacy) as address:
        seed(root)
        yield address


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--node", default="node")
    parser.add_argument("--screenshots", type=lambda value: Path(value).resolve())
    parser.add_argument("--baseline-server", type=lambda value: Path(value).resolve())
    parser.add_argument("--baseline-dist", type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-main-chat-web-") as tmp:
        root = Path(tmp)
        dist = WEB / "dist"
        if not args.screenshots:
            # Self-contained HTTP regression for the Rust job (no Web build).
            dist = root / "dist"
            assets = dist / "assets"
            assets.mkdir(parents=True)
            (dist / "index.html").write_text("<title>Tend fixture</title>")
            (assets / "index-ab-dEf_9.js").write_bytes(b"fixture\n" * 60)
            (assets / "index-ab-dEf_9.js.gzip").write_bytes(gzip.compress(b"fixture\n" * 60))
            (assets / "index-ab-dEf_9.js.br").write_bytes(
                bytes.fromhex("1bdf01f81da9539fbb706596960a727859465717bc850324bd03"))
            (assets / "unhashed.js").touch()
            (assets / "chunk-abcdefgh.js").touch()
        with instance(args.server, dist, root / "new") as address:
            assert_http(address, root / "new", dist)
            if args.screenshots:
                env = {**os.environ, "TEND_URL": f"http://{address}", "TEND_TOKEN": TOKEN,
                       "TEND_SCREENSHOTS": str(args.screenshots), "TEND_FIXTURE_ROOT": str(root / "new")}
                command = [args.node, WEB / "tests/main-chat-web.mjs"]
                if args.baseline_server and args.baseline_dist:
                    with instance(args.baseline_server, args.baseline_dist, root / "old", legacy=True) as baseline:
                        subprocess.run(command, env={**env, "TEND_BASELINE_URL": f"http://{baseline}"},
                                       check=True, timeout=100)
                else:
                    subprocess.run(command, env=env, check=True, timeout=100)


if __name__ == "__main__":
    main()
