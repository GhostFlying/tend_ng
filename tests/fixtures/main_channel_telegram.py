"""Telegram Bot API fixture. The provider retains updates until the consumer advances its offset."""
from contextlib import contextmanager
from email.parser import BytesParser
from email.policy import default
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread
import time


class Telegram:
    def __init__(self):
        self.updates = []
        self.sent = []
        self.initial_text = {}
        self.resources = {}
        self.unavailable = False

    def input(self, message_id, **fields):
        message = {"message_id": message_id, "date": int(time.time()), "chat": {"type": "private", "id": 42},
                   "from": {"id": 42, "is_bot": False}, **fields}
        self.updates.append({"update_id": len(self.updates) + 1, "message": message})

    def approve(self, message, version):
        event = {"id": str(len(self.updates) + 1), "from": {"id": 42, "is_bot": False},
                 "message": message, "data": f"tend:approve:{version}"}
        self.updates.append({"update_id": len(self.updates) + 1, "callback_query": event})


@contextmanager
def telegram():
    state = Telegram()

    class Bot(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            prefix = "/file/bot123:fixture/"
            assert self.path.startswith(prefix), self.path
            data = state.resources[self.path[len(prefix):]]
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_POST(self):
            method = self.path.removeprefix("/bot123:fixture/")
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            mime = self.headers.get("Content-Type", "")
            if mime.startswith("multipart/"):
                fields = {}
                parts = BytesParser(policy=default).parsebytes(f"Content-Type: {mime}\r\n\r\n".encode() + raw)
                for part in parts.iter_parts():
                    name = part.get_param("name", header="Content-Disposition")
                    content = part.get_payload(decode=True)
                    fields[name] = content if part.get_filename() else content.decode()
            else:
                fields = json.loads(raw or b"{}")
            if method == "getMe":
                result = {"id": 123, "username": "fixture_bot", "is_bot": True}
            elif method == "getWebhookInfo":
                result = {"url": "", "pending_update_count": 0, "has_custom_certificate": False}
            elif method == "getUpdates":
                offset = int(fields.get("offset", 0))
                result = [r for r in state.updates if r["update_id"] >= offset][:int(fields.get("limit", 100))]
            elif method == "getFile":
                key = fields["file_id"]
                result = {"file_id": key, "file_path": key, "file_size": len(state.resources[key])}
            elif method == "answerCallbackQuery":
                result = True
            elif method == "editMessageText":
                assert int(fields["chat_id"]) == 42
                [(result, previous)] = [(m, f) for m, f in state.sent if m["message_id"] == fields["message_id"]]
                previous.pop("rich_message", None)
                previous.pop("text", None)
                previous.update(fields)
            elif method in ("sendMessage", "sendRichMessage", "sendPhoto", "sendDocument"):
                if method == "sendRichMessage":
                    assert fields["rich_message"]["markdown"] and "text" not in fields, fields
                if state.unavailable:
                    denied = json.dumps({"ok": False, "error_code": 429, "description": "Too Many Requests",
                                         "parameters": {"retry_after": 1}}).encode()
                    self.send_response(429)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(denied)))
                    self.end_headers()
                    self.wfile.write(denied)
                    return
                assert int(fields["chat_id"]) == 42, fields
                result = {"message_id": 1000 + len(state.sent), "date": int(time.time()),
                          "chat": {"id": 42, "type": "private"}, "from": {"id": 123, "is_bot": True}}
                state.initial_text[result["message_id"]] = fields.get("text") or fields.get("rich_message", {}).get("markdown")
                state.sent.append((result, fields))
            else:
                raise AssertionError(method)
            body = json.dumps({"ok": True, "result": result}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Bot) as api:
        state.url = f"http://127.0.0.1:{api.server_port}"
        thread = Thread(target=api.serve_forever)
        thread.start()
        try:
            yield state
        finally:
            api.shutdown()
            thread.join()
