"""Telegram Bot API fixture. The provider retains updates until the consumer advances its offset."""
from contextlib import contextmanager
from email.parser import BytesParser
from email.policy import default
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Event, Thread
import time


class Telegram:
    def __init__(self):
        self.updates = []
        self.sent = []
        self.requests = []
        self.album_outcomes = {}
        self.rejected_photos = set()
        self.initial_text = {}
        self.resources = {}
        self.reactions = []
        self.hold_reaction_on = None
        self.reaction_started = Event()
        self.release_reaction = Event()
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

        def response(self, status, payload):
            body = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def published(self, fields, group=None):
            result = {"message_id": 1000 + len(state.sent), "date": int(time.time()),
                      "chat": {"id": 42, "type": "private"}, "from": {"id": 123, "is_bot": True}}
            if group is not None:
                result["media_group_id"] = group
            state.initial_text[result["message_id"]] = fields.get("text") or fields.get("rich_message", {}).get("markdown")
            state.sent.append((result, fields))
            return result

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
            elif method == "setMessageReaction":
                assert fields["chat_id"] == 42
                reaction = fields["reaction"]
                assert reaction in ([], [{"type": "emoji", "emoji": "👀"}])
                target = fields["message_id"]
                if target == state.hold_reaction_on and reaction:
                    state.reaction_started.set()
                    assert state.release_reaction.wait(timeout=45)
                state.reactions.append((target, bool(reaction)))
                result = True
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
            elif method in ("sendMessage", "sendRichMessage", "sendPhoto", "sendDocument", "sendMediaGroup"):
                state.requests.append((method, fields))
                if method == "sendRichMessage":
                    assert fields["rich_message"]["markdown"] and "text" not in fields, fields
                if state.unavailable:
                    self.response(429, {"ok": False, "error_code": 429, "description": "Too Many Requests",
                                        "parameters": {"retry_after": 1}})
                    return
                assert int(fields["chat_id"]) == 42, fields
                if method == "sendMediaGroup":
                    media = json.loads(fields["media"])
                    assert 2 <= len(media) <= 10
                    photo_fields = [m["media"].removeprefix("attach://") for m in media]
                    assert len(photo_fields) == len(set(photo_fields)) and all(
                        m["type"] == "photo" and m["media"].startswith("attach://") for m in media
                    ), media
                    photos = [fields[field] for field in photo_fields]
                    assert all(isinstance(p, bytes) and p for p in photos)
                    outcome = state.album_outcomes.get(photos[0])
                    if outcome == "media-parse":
                        self.response(400, {"ok": False, "error_code": 400,
                                            "description": "Bad Request: can't parse media JSON object"})
                        return
                    if outcome == "flood":
                        self.response(429, {"ok": False, "error_code": 429,
                                            "description": "Too Many Requests: retry after 1",
                                            "parameters": {"retry_after": 1}})
                        return
                    if outcome == "drop":
                        self.close_connection = True
                        return
                    group = f"album-{len(state.sent)}"
                    partial_errors = {
                        "partial-missing": (400, 'Bad Request: Failed to send message #2 with the error message "Message was not sent"'),
                        "partial-dimensions": (400, 'Bad Request: Failed to send message #2 with the error message "PHOTO_INVALID_DIMENSIONS"'),
                        "partial-server": (500, "Internal Server Error: sent message was immediately deleted and can't be returned"),
                    }
                    if outcome in partial_errors:
                        self.published({"photo": photos[0]}, group)
                        status, description = partial_errors[outcome]
                        self.response(status, {"ok": False, "error_code": status, "description": description})
                        return
                    result = [self.published({"photo": photo}, group) for photo in photos]
                    if outcome == "short":
                        result = result[1:]
                    elif outcome == "duplicate":
                        result[-1] = result[0]
                else:
                    if method == "sendPhoto" and fields["photo"] in state.rejected_photos:
                        self.response(400, {"ok": False, "error_code": 400})
                        return
                    result = self.published(fields)
            else:
                raise AssertionError(method)
            self.response(200, {"ok": True, "result": result})

    with ThreadingHTTPServer(("127.0.0.1", 0), Bot) as api:
        state.url = f"http://127.0.0.1:{api.server_port}"
        thread = Thread(target=api.serve_forever)
        thread.start()
        try:
            yield state
        finally:
            api.shutdown()
            thread.join()
