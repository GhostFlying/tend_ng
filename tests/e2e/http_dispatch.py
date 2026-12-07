"""Check foreground admission and Runner progress on an isolated loopback Server."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import select
import socket
import sqlite3
import sys
import tempfile
import time

from chat import server
from web_session import TOKEN, attributes, login, web_headers


def exercise(root, addr, pid):
    auth = {"Authorization": f"Bearer {TOKEN}"}
    chat = "/api/v1/chats/main/messages"
    sync_path = "/api/v1/runners/fixture/sync"
    origin = web_headers(f"http://{addr}")
    cookie, _ = attributes(login(addr, origin, False)[1])
    web = {"Cookie": cookie, **origin}

    def call(method, path, body=None, headers=auth, status=200):
        with closing(HTTPConnection(addr, timeout=2)) as client:
            payload = json.dumps(body) if isinstance(body, dict) else body
            client.request(method, path, payload, headers)
            response = client.getresponse()
            data = response.read()
            assert response.status == status, (method, path, response.status, data)
            return json.loads(data) if data else None

    agent = {"id": "owner", "category": "issue-router", "revision": "1"}
    profile = {"runner_id": "fixture", "host_id": "host", "repos": [], "agents": [agent],
               "slot_limit": 1, "running_slots": 0, "available_for_assignment": 0}

    def sync(**changes):
        return call("POST", sync_path, {"protocol": 2, "profile": {**profile, **changes}, "receipts": []})

    sync()
    contract = {"placement": {"assignment_id": "claim", "runner_id": "fixture", "host_id": "host",
                              "agent": agent},
                "task_id": "task", "issue_id": "issue", "source_message_id": "source",
                "chat_id": "main", "work": {"title": "fixture", "objective": "fixture"}}
    with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
        seq = db.execute("INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','fixture')").lastrowid
        db.execute("INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',?,'fixture','')", (seq,))
        db.execute("INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) "
                   "VALUES('task','issue','issue-router','assigned','[]','[]')")
        db.execute("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) "
                   "VALUES('claim','task','fixture',?,'reserved',unixepoch()+60)", (json.dumps(contract),))
        db.execute("UPDATE tasks SET current_assignment='claim' WHERE id='task'")
        db.execute("INSERT INTO issue_group_settings VALUES(1)")

    def open_socket(stack):
        host, port = addr.rsplit(":", 1)
        return stack.enter_context(socket.create_connection((host, int(port)), timeout=2))

    def incomplete(stack, path, headers):
        sock = open_socket(stack)
        head = "".join(f"{k}: {v}\r\n" for k, v in headers.items() if k != "Host")
        sock.sendall((f"POST {path} HTTP/1.1\r\nHost: {addr}\r\n{head}Expect: 100-continue\r\n"
                      "Content-Length: 2048\r\nConnection: close\r\n\r\n").encode())
        with sock.makefile("rb") as reader:
            assert reader.readline().startswith(b"HTTP/1.1 100")
            assert reader.readline() == b"\r\n"
        return sock

    proc = Path(f"/proc/{pid}")

    def resources():
        return len(list((proc / "task").iterdir())), len(list((proc / "fd").iterdir()))

    def wait_for_disconnects():
        # The fixture owns this IPv4 loopback listener. A closed TCP entry can
        # remain in TIME_WAIT with inode zero after its socket has been released.
        port = int(addr.rsplit(":", 1)[1])
        deadline = time.monotonic() + 2
        while True:
            rows = [line.split() for line in (proc / "net/tcp").read_text().splitlines()[1:]]
            accepted = [row for row in rows if int(row[1].split(":")[1], 16) == port
                        and row[3] != "0A" and row[9] != "0"]
            if not accepted:
                return
            assert time.monotonic() < deadline, accepted
            time.sleep(.01)

    # Absent, Cookie and Bearer exercise the original negative routes and action-level checks.
    call("GET", "/health", headers={}, status=401)
    call("GET", "/unknown", headers=web, status=401)
    call("GET", "/unknown", status=404)
    call("PATCH", chat, headers=web, status=401)
    call("PATCH", chat, status=405)
    call("POST", sync_path, {}, web, 401)
    group = "/api/v1/issues/issue/feishu-group"
    call("GET", group, headers=web, status=401)
    call("POST", group, {"operation_id": "create", "action": "create"}, web)
    for action in ["bind", "stop"]:
        command = {"operation_id": action, "action": action}
        if action == "bind":
            command["chat_id"] = "oc_fixture"
        call("POST", group, command, web, 403)
    call("POST", group, {"operation_id": "stop", "action": "stop"})
    call("POST", chat, {}, {"Cookie": cookie}, 403)
    call("POST", chat, {}, {**web, "Authorization": "invalid"}, 401)
    call("GET", "/health")

    wait_for_disconnects()
    before_threads, before_fds = resources()
    with ExitStack() as stack, ExitStack() as blockers:
        # Keep a file writer blocked at the socket and a login blocked reading its body.
        slow = open_socket(blockers)
        slow.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        slow.sendall(f"GET /assets/slow.js HTTP/1.1\r\nHost: {addr}\r\n\r\n".encode())
        assert slow.recv(256).startswith(b"HTTP/1.1 200")
        incomplete(blockers, "/api/v1/web/session", {**auth, **origin})
        call("GET", chat, headers=web)
        incomplete(blockers, chat, web)
        incomplete(blockers, chat, auth)

        # Four workers are occupied. Exactly eight of the next 32 wait for a worker.
        pending = []
        for _ in range(32):
            client = open_socket(stack)
            client.sendall(f"GET /health HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n".encode())
            pending.append(client)
        deadline = time.monotonic() + 2
        while len(pending) > 8:
            ready, _, _ = select.select(pending, [], [], max(0, deadline - time.monotonic()))
            assert ready, f"{len(pending)} ordinary requests still waiting"
            for client in ready:
                assert client.recv(256).startswith(b"HTTP/1.1 503")
                pending.remove(client)
        begin = time.monotonic()
        delivery = sync(running_slots=1)
        assert [a["placement"]["assignment_id"] for a in delivery["assignments"]] == ["claim"]
        assert sync(running_slots=1)["confirmed_receipts"] == []
        elapsed = time.monotonic() - begin
        assert elapsed < 2
        threads, fds = resources()
        assert threads == before_threads and fds <= before_fds + 40, (threads, fds, before_threads, before_fds)
        print(f"PASS four active, eight queued, 24 HTTP 503; Runner heartbeat and delivery {elapsed:.3f}s; "
              f"threads {before_threads}->{threads}, descriptors {before_fds}->{fds}")

        # Keep queued clients alive while releasing the blocked workers. A 200
        # on every pending request proves the queue has actually drained.
        blockers.close()
        for client in pending:
            with client.makefile("rb") as reader:
                assert reader.readline().startswith(b"HTTP/1.1 200")
    wait_for_disconnects()

    with ExitStack() as stack:
        for i in range(104):
            client = stack.enter_context(closing(HTTPConnection(addr, timeout=2)))
            client.request("GET", "/health", headers=auth)
            reply = client.getresponse()
            assert reply.status == (200 if i < 96 else 503), (i, reply.status)
            reply.read()
        assert sync(running_slots=1)["assignments"][0]["task_id"] == "task"
    print("PASS 96 foreground keep-alives, eight excess rejected, Runner delivery available")

    wait_for_disconnects()
    # Before HTTP headers there is no route identity. Accept only a bounded number of sockets.
    with ExitStack() as stack:
        idle = [open_socket(stack) for _ in range(144)]
        for sock in idle[128:]:
            assert sock.recv(1) == b""
        threads, fds = resources()
        assert threads == before_threads and before_fds + 126 <= fds <= before_fds + 130, (threads, fds)
        print(f"PASS 128 pre-header slots, 16 excess closed; threads {threads}, descriptors {fds}")
    wait_for_disconnects()
    call("GET", "/health")

    # Hold the actual SQLite write lock. Independent reads and an unchanged heartbeat can finish.
    with ThreadPoolExecutor(1) as pool, closing(sqlite3.connect(root / "server.sqlite")) as db:
        db.execute("BEGIN IMMEDIATE")
        body = {"operation_id": "lock-boundary", "text": "same-operation"}
        with ExitStack() as stack:
            writer = incomplete(stack, chat, web)
            writer.sendall(json.dumps(body).ljust(2048).encode())
            duplicate = pool.submit(call, "POST", chat, body)
            assert call("GET", chat, headers=web)
            assert sync(running_slots=1)["assignments"][0]["task_id"] == "task"
            assert not select.select([writer], [], [], 0.1)[0]
            assert not duplicate.done()
            assert db.execute("SELECT count(*) FROM chat_messages WHERE operation_id='lock-boundary'").fetchone() == (0,)
            db.commit()
            assert writer.recv(256).startswith(b"HTTP/1.1 200")
            receipt = duplicate.result()
            assert db.execute("SELECT id FROM chat_messages WHERE operation_id='lock-boundary'").fetchall() == [(receipt["message_id"],)]
    print("PASS reads and issued Runner delivery during BEGIN IMMEDIATE; one committed Chat operation after release")

    # Resume the historical issue-router claim with the current sync protocol.
    contents = b"The original Coordinator deliverable."
    observation = {"assignment_id": "claim", "task_id": "task", "run_id": "run",
                   "thread_id": "thread", "turn_id": "turn"}

    def run_event(event, **phase):
        return {"kind": "run", "data": {**observation, "event_id": event, "phase": phase}}

    def operation(op, kind, **fields):
        return {"kind": "operation", "data": {"assignment_id": "claim", "run_id": "run",
                "operation_id": op, "action": {"kind": kind, **fields}}}

    batch = {"protocol": 2, "profile": profile,
             "receipts": [{"assignment_id": "claim", "decision": {"status": "accepted"}}],
             "records": [run_event("started", state="started"),
                         operation("file", "submit_artifact", name="original.txt", bytes=len(contents)),
                         operation("report", "report_issue", summary="Attached original", artifact_ids=["file"]),
                         operation("close", "close_issue", summary="Delivered"),
                         run_event("stopped", state="stopped", outcome="completed")]}
    reply = call("POST", sync_path, batch)
    assert reply["confirmed_receipts"] == ["claim"] and reply["confirmed_runs"] == ["started", "stopped"]
    assert reply["confirmed_operations"] == ["file", "report", "close"] and reply["uploads"] == ["file"]
    with closing(sqlite3.connect(root / "server.sqlite")) as db:
        assert db.execute("SELECT state FROM issues WHERE id='issue'").fetchone() == ("open",)
        assert db.execute("SELECT status FROM tasks WHERE id='task'").fetchone() == ("completed",)
    assert call("PUT", "/api/v1/runners/fixture/artifacts/file", contents) == {"id": "file"}
    assert call("POST", sync_path, batch)["confirmed_runs"] == ["started", "stopped"]
    assert call("PUT", "/api/v1/runners/fixture/artifacts/file", contents) == {"id": "file"}
    assert (root / "server.artifacts" / "file").read_bytes() == contents
    with closing(sqlite3.connect(root / "server.sqlite")) as db:
        assert db.execute("SELECT state FROM issues WHERE id='issue'").fetchone() == ("closed",)
        assert db.execute("SELECT status FROM tasks WHERE id='task'").fetchone() == ("completed",)
        assert db.execute("SELECT report_id,artifact_id FROM report_artifacts").fetchall() == [("report", "file")]
        assert db.execute("SELECT count(*) FROM issue_activity WHERE issue_id='issue' AND current='closed'").fetchone() == (1,)
    print("PASS historical Coordinator synced the original artifact, report and Issue closure")


def main():
    with tempfile.TemporaryDirectory(prefix="tend-http-dispatch-") as directory:
        root = Path(directory)
        dist = root / "web"
        (dist / "assets").mkdir(parents=True)
        (dist / "index.html").touch()
        with (dist / "assets" / "slow.js").open("wb") as asset:
            asset.truncate(32 * 1024 * 1024)
        env = {**os.environ, "CODEX_HOME": str(root / "codex"), "TEND_TOKEN": TOKEN}
        pid = root / "pid"
        with server(Path(sys.argv[1]).resolve(), root, env, web_dir=dist, pid_file=pid) as addr:
            exercise(root, addr, int(pid.read_text()))


if __name__ == "__main__":
    main()
