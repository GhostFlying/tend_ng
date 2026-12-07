"""Telegram Bot API fixture. The provider retains updates until the consumer advances its offset."""
from contextlib import contextmanager
from email.parser import BytesParser
from email.policy import default
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Condition, Event, Thread
import time


class Telegram:
    def __init__(self):
        self.updates = []
        self.updated = Condition()
        self.next_message_id = 1000
        self.forum = -1001234567890
        self.topics = {}
        self.topic_calls = []
        self.topic_state_requests = []
        self.topic_create_gate = None
        self.topic_state_errors = {}
        self.room_reactions = []
        self.edits = []
        self.polling = 0
        self.max_polling = 0
        self.drop_text_once = set()
        self.drop_before_text_once = set()
        self.reject_text_once = set()
        self.reply_failures = {}
        self.reject_edits = set()
        self.hold_settlement = set()
        self.settlement_attempts = []

        self.sent = []
        self.requests = []
        self.album_outcomes = {}
        self.rejected_photos = set()
        self.initial_text = {}
        self.resources = {}
        self.file_failures = {}
        self.file_requests = []
        self.file_gates = {}
        self.reported_file_sizes = {}
        self.forum_owner = {"status": "member"}
        self.reactions = []
        self.hold_reaction_on = None
        self.reaction_started = Event()
        self.release_reaction = Event()
        self.unavailable = False

    def input(self, message_id, **fields):
        message = {"message_id": message_id, "date": int(time.time()), "chat": {"type": "private", "id": 42},
                   "from": {"id": 42, "is_bot": False}, **fields}
        self.update(message=message)

    def update(self, **fields):
        with self.updated:
            self.updates.append({"update_id": len(self.updates) + 1, **fields})
            self.updated.notify_all()

    def allocate_message_id(self):
        with self.updated:
            message_id = self.next_message_id
            self.next_message_id += 1
            return message_id

    def room_input(self, chat, message_id, *, thread=None, owner=True, **fields):
        if message_id is None:
            message_id = self.allocate_message_id()
        self.input(message_id, chat={"id": chat, "type": "supergroup"},
                   **{"from": {"id": 42 if owner else 56, "is_bot": False, "first_name": "Fixture"}},
                   **({"message_thread_id": thread, "is_topic_message": True} if thread else {}), **fields)
        return message_id

    def approve(self, message, version):
        self.click(message, f"tend:approve:{version}")

    def click(self, message, data="tend:new_issue", query=None):
        event = {"id": str(len(self.updates) + 1), "from": {"id": 42, "is_bot": False},
                 "message": message, "data": data}
        if query is not None:
            event["id"] = query
        self.update(callback_query=event)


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
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

        def published(self, fields, group=None):
            result = {"message_id": state.allocate_message_id(), "date": int(time.time()),
                      "chat": {"id": int(fields.get("chat_id", 42)), "type": "private"},
                      "from": {"id": 123, "is_bot": True}}
            if result["chat"]["id"] < 0:
                result["chat"]["type"] = "supergroup"
            if "message_thread_id" in fields:
                result["message_thread_id"] = int(fields["message_thread_id"])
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
            elif method == "getChat":
                assert fields["chat_id"] == state.forum
                result = {"id": state.forum, "type": "supergroup", "is_forum": True}
            elif method == "getChatMember":
                assert fields["chat_id"] == state.forum
                result = state.forum_owner if fields["user_id"] == 42 else {
                    "status": "administrator", "can_manage_topics": True}
            elif method == "getUpdates":
                offset = int(fields.get("offset", 0))
                with state.updated:
                    state.polling += 1
                    state.max_polling = max(state.max_polling, state.polling)
                    try:
                        state.updated.wait_for(lambda: any(r["update_id"] >= offset for r in state.updates),
                                               timeout=fields.get("timeout", 0))
                        result = [r for r in state.updates if r["update_id"] >= offset][:int(fields.get("limit", 100))]
                    finally:
                        state.polling -= 1
            elif method == "createForumTopic":
                assert fields["chat_id"] == state.forum
                name = fields["name"]
                assert 0 < len(name) <= 128
                thread = 10 + len(state.topics)
                state.topics[thread] = {"name": name, "closed": False}
                state.topic_calls.append((method, thread, name))
                if state.topic_create_gate is not None:
                    assert state.topic_create_gate.wait(20), "test did not release the create receipt"
                result = {"message_thread_id": thread, "name": name}
            elif method in {"editForumTopic", "closeForumTopic", "reopenForumTopic"}:
                state.topic_state_requests.append((method, fields))
                assert fields["chat_id"] == state.forum
                thread = fields["message_thread_id"]
                topic = state.topics[thread]
                value = fields.get("name")
                state.topic_calls.append((method, thread, value))
                if method == "editForumTopic":
                    assert 0 < len(value) <= 128
                    topic["name"] = value
                else:
                    topic["closed"] = method == "closeForumTopic"
                result = True
                if (error := state.topic_state_errors.pop((method,thread),None)):
                    self.response(400, {"ok":False,"error_code":400,"description":error})
                    return
            elif method == "pinChatMessage":
                assert fields["chat_id"] == state.forum and fields["disable_notification"] is True
                assert any(m["message_id"] == fields["message_id"] for m, _ in state.sent)
                state.topic_calls.append((method, fields["message_id"], None))
                result = True
            elif method == "setMessageReaction":
                assert fields["chat_id"] == 42 or fields["chat_id"] < 0
                reaction = fields["reaction"]
                assert reaction in ([], [{"type": "emoji", "emoji": "👀"}])
                target = fields["message_id"]
                if target == state.hold_reaction_on and reaction:
                    state.reaction_started.set()
                    assert state.release_reaction.wait(timeout=45)
                if fields["chat_id"] == 42:
                    state.reactions.append((target, bool(reaction)))
                state.room_reactions.append((fields["chat_id"], target, bool(reaction)))
                result = True
            elif method == "getFile":
                key = fields["file_id"]
                state.file_requests.append(key)
                if gate := state.file_gates.get(key):
                    assert gate.wait(timeout=15), key
                if key not in state.resources and key in state.file_failures:
                    code = state.file_failures[key]
                    self.response(code, {"ok":False,"error_code":code,
                                         "description":"wrong file_id or the file is temporarily unavailable"})
                    return
                result = {"file_id": key, "file_path": key,
                          "file_size": state.reported_file_sizes.get(key, len(state.resources[key]))}
            elif method == "answerCallbackQuery":
                result = True
            elif method == "editMessageText":
                if fields.get("text") in {"本轮已结束", "已更新报告"}:
                    state.settlement_attempts.append(fields["message_id"])
                    if fields["message_id"] in state.hold_settlement:
                        self.response(429, {"ok":False,"error_code":429,"description":"Too Many Requests"})
                        return
                if fields["message_id"] in state.reject_edits:
                    self.response(400, {"ok":False,"error_code":400,"description":"message to edit not found"})
                    return
                state.edits.append(fields.copy())
                [(result, previous)] = [(m, f) for m, f in state.sent if m["message_id"] == fields["message_id"]]
                assert result["chat"]["id"] == int(fields["chat_id"])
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
                assert int(fields["chat_id"]) == 42 or int(fields["chat_id"]) < 0, fields
                reply_parameters = fields.get("reply_parameters", {})
                if isinstance(reply_parameters, str):
                    reply_parameters = json.loads(reply_parameters)
                reply = reply_parameters.get("message_id")
                if code := state.reply_failures.get((int(fields["chat_id"]), reply)):
                    self.response(code, {"ok":False,"error_code":code,
                                         "description":"message to reply not found" if code == 400 else "Too Many Requests"})
                    return
                if int(fields["chat_id"]) == state.forum and "message_thread_id" in fields:
                    topic = state.topics[int(fields["message_thread_id"])]
                    if topic["closed"]:
                        self.response(400, {"ok":False,"error_code":400,"description":"TOPIC_CLOSED"})
                        return
                text = fields.get("text") or fields.get("rich_message", {}).get("markdown", "")
                for needle in tuple(state.drop_before_text_once):
                    if needle in text:
                        state.drop_before_text_once.remove(needle)
                        self.close_connection = True
                        return
                for needle in tuple(state.reject_text_once):
                    if needle in text:
                        state.reject_text_once.remove(needle)
                        self.response(400, {"ok":False,"error_code":400,"description":"fixture progress rejected"})
                        return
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
                    text = state.initial_text[result["message_id"]] or ""
                    for needle in tuple(state.drop_text_once):
                        if needle in text:
                            state.drop_text_once.remove(needle)
                            self.close_connection = True
                            return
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
