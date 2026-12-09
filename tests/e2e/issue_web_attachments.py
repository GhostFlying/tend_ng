"""Verify Issue uploads against an isolated Tend Server and optional real browser."""
import argparse
import http.client
import io
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
from urllib.parse import urlencode
import zipfile

from main_chat_web import TOKEN, WEB, instance

ISSUE = "fixture-owner"
CHILD = "fixture-child"
AUTH = {"Authorization": f"Bearer {TOKEN}"}
MIB = 1024 * 1024


def office_document():
    result = io.BytesIO()
    with zipfile.ZipFile(result, "w") as archive:
        archive.writestr("[Content_Types].xml", """<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
 <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
 <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>""")
        archive.writestr("_rels/.rels", """<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
 <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>""")
        archive.writestr("word/document.xml", """<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
 <w:body><w:p><w:r><w:t>Original discussion attachment</w:t></w:r></w:p></w:body>
</w:document>""")
    return result.getvalue()


def setup(root):
    with sqlite3.connect(root / "server.sqlite") as db:
        db.executescript("""
            UPDATE issues SET title='页面验收', objective='核对页面截图和说明' WHERE id='fixture-owner';
            INSERT INTO issues(id,source_seq,title,objective,parent_issue_id)
                VALUES('fixture-child',57,'移动端检查','','fixture-owner');
            INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                VALUES('fixture-child-task','fixture-child','fixture','accepted','[]','[]');
            INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
                ('fixture-note','fixture-owner','agent','Fixture','请附上截图和验收说明。'),
                ('fixture-child-note','fixture-child','agent','Fixture','请核对移动端截图。');
        """)
        return db.execute("SELECT number FROM issue_short_numbers WHERE issue_id=?", (ISSUE,)).fetchone()[0]


def request(address, method, path, data=None, *, auth=True, length=None, extra=None):
    headers = dict(AUTH) if auth else {}
    headers.update(extra or {})
    if length is not None:
        headers["Content-Length"] = str(length)
    if isinstance(data, dict):
        data = json.dumps(data).encode()
        headers["Content-Type"] = "application/json"
    client = http.client.HTTPConnection(address, timeout=15)
    try:
        client.request(method, path, body=data, headers=headers)
        response = client.getresponse()
        return response.status, dict(response.headers.items()), response.read()
    finally:
        client.close()


def check_api(address, number, root):
    uploads = f"/api/v1/issues/{number}/uploads"
    messages = f"/api/v1/issues/{ISSUE}/messages"

    def endpoint(key, name, base=uploads):
        return f"{base}/{key}?{urlencode({'name': name})}"

    def stage(key, name, data):
        code, _, result = request(address, "PUT", endpoint(key, name), data)
        assert code == 200, (code, result)
        return json.loads(result)

    def post(data, code=200, path=messages):
        actual, _, result = request(address, "POST", path, data)
        assert actual == code, (actual, result)
        return json.loads(result)

    for name in ("note.html", "note.svg", "disguised.png", "document.pdf"):
        assert request(address, "PUT", endpoint("bad-type", name), b"<b>fixture</b>")[0] == 415
    for name in ("../escape.txt", r"folder\escape.txt", "new\nline.txt", ".."):
        assert request(address, "PUT", endpoint("bad-name", name), b"fixture")[0] == 400
    assert request(address, "PUT", endpoint("..%2Foutside", "notes.txt"), b"fixture")[0] == 400
    assert request(address, "PUT", endpoint("large", "large.txt"), length=16 * MIB + 1)[0] == 413
    unauth = endpoint("unauth", "note.txt")
    assert request(address, "PUT", unauth, b"fixture", auth=False)[0] == 403
    assert request(address, "PUT", unauth, b"fixture", auth=False,
                   extra={"Origin": f"http://{address}", "X-Tend-Web": "1"})[0] == 401
    assert request(address, "GET", endpoint("missing", "note.txt"))[0] == 404

    data = b"<strong>plain fixture</strong>"
    first = stage("issue-original", "  检查 说明.txt  ", data)
    assert first["name"] == "检查 说明.txt"
    assert stage("issue-original", first["name"], data) == first
    code, _, result = request(address, "GET", endpoint("issue-original", first["name"]))
    assert code == 200 and json.loads(result) == first
    assert request(address, "PUT", endpoint("issue-original", first["name"]), b"changed")[0] == 409
    other = stage("issue-second", "notes.md", b"# Acceptance")
    unknown = "/api/v1/issues/not-a-real-issue/uploads"
    assert request(address, "PUT", endpoint("unknown-issue", "note.txt", unknown), data)[0] == 404
    path = f"/api/v1/artifacts/{first['id']}"
    assert request(address, "GET", path, auth=False)[0] == 401
    code, headers, original = request(address, "GET", path)
    headers = {key.lower(): value for key, value in headers.items()}
    assert code == 200 and original == data
    assert headers["content-type"] == "text/plain"
    assert headers["x-content-type-options"] == "nosniff"
    assert headers["content-disposition"].startswith("attachment; filename*=UTF-8''")
    assert "%20" in headers["content-disposition"]
    doc = office_document()
    document = stage("office", "验收记录.docx", doc)
    code, headers, original = request(address, "GET", f"/api/v1/artifacts/{document['id']}")
    headers = {key.lower(): value for key, value in headers.items()}
    assert code == 200 and original == doc
    assert headers["content-type"] == "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    assert headers["content-disposition"].startswith("attachment;")
    assert headers["x-content-type-options"] == "nosniff"
    assert request(address, "PUT", endpoint("mislabelled-doc", "broken.docx"), data)[0] == 415

    raw_message = {"operation_id": "issue-has-files", "text": "", "reply_to": "fixture-child-note",
                   "attachment_ids": [first["id"], other["id"]]}
    own_message = {**raw_message, "reply_to": None}
    post(own_message, 400, f"/api/v1/issues/{CHILD}/messages")
    post(own_message, 400, "/api/v1/chats/main/messages")
    post({**raw_message, "attachment_ids": [first["id"]] * 2}, 400)
    post({**raw_message, "attachment_ids": [first["id"]] * 9}, 400)
    # Distinct staged files below the per-file limit may still exceed the total.
    large = [stage(f"total-{i}", "large.txt", b"x" * (11 * MIB))["id"] for i in range(3)]
    post({**raw_message, "attachment_ids": large}, 400)

    receipt = post(raw_message)
    assert post(raw_message) == receipt
    post({**raw_message, "attachment_ids": list(reversed(raw_message["attachment_ids"]))}, 409)
    message_id = receipt["message_id"]
    for endpoint_path in (messages, messages + "?before=9223372036854775807",
                          messages + "?timeline=activity", f"/api/v1/issues/{CHILD}/messages"):
        code, _, body = request(address, "GET", endpoint_path)
        assert code == 200, body
        matches = [row for row in json.loads(body)["messages"] if row["id"] == message_id]
        assert len(matches) == 1
        [message] = matches
        assert message["issue_id"] == CHILD and message["text"] == ""
        assert message["artifacts"] == [first, other]
    with sqlite3.connect(root / "server.sqlite") as db:
        rows = db.execute("SELECT task_id, payload FROM issue_inputs WHERE id=?", (message_id,)).fetchall()
        assert len(rows) == 1 and rows[0][0] == "fixture-child-task", rows
        assert json.loads(rows[0][1])["message"]["artifacts"] == [first, other]
    print("PASS Issue upload scope, size/type/name checks, immutable receipt, download, quoted owner input and replay",
          flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--web", action="store_true")
    parser.add_argument("--screenshots", type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-issue-web-attachments-") as directory:
        root = Path(directory)
        if not args.web:
            dist = root / "web"
            dist.mkdir()
            (dist / "index.html").write_text("<title>Tend fixture</title>")
            with instance(args.server, dist, root / "api") as address:
                check_api(address, setup(root / "api"), root / "api")
            return
        office = root / "acceptance.docx"
        office.write_bytes(office_document())
        for width in (1440, 390):
            run = root / f"web-{width}"
            with instance(args.server, WEB / "dist", run) as address:
                number = setup(run)
                env = {**os.environ, "TEND_URL": f"http://{address}", "TEND_TOKEN": TOKEN,
                       "TEND_ISSUE_NUMBER": str(number), "TEND_ISSUE_ID": ISSUE,
                       "TEND_OFFICE_FIXTURE": str(office)}
                if args.screenshots:
                    env["TEND_SCREENSHOTS"] = str(args.screenshots)
                subprocess.run(["node", WEB / "tests/issue-web-attachments.mjs", str(width)],
                               env=env, check=True, timeout=110)


if __name__ == "__main__":
    main()
