"""Minimal JSON-RPC client for real App Server fixtures."""
from collections import deque
import json
from queue import Queue
from threading import Thread


class AppServer:
    def __init__(self, process):
        self.process = process
        self.counter = 0
        self.frames = Queue()
        self.pending = deque()
        self.worker = Thread(target=self.read_frames)
        self.worker.start()

    def read_frames(self):
        for line in self.process.stdout:
            self.frames.put(json.loads(line))
        self.frames.put(None)

    def receive(self):
        return self.pending.popleft() if self.pending else self.next_frame()

    def next_frame(self):
        message = self.frames.get(timeout=30)
        assert message is not None, "App Server closed its stream"
        return message

    def call(self, method, params, notify=False):
        self.counter += 1
        frame = {"method": method, "params": params}
        if not notify:
            frame["id"] = self.counter
        self.process.stdin.write(json.dumps(frame) + "\n")
        self.process.stdin.flush()
        if notify:
            return
        while True:
            message = self.next_frame()
            if message.get("id") == self.counter:
                assert "result" in message, message
                return message["result"]
            self.pending.append(message)
