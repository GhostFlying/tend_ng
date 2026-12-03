"""Synthetic Feishu user reader for the selected-board-todo Router replay."""
import json
from pathlib import Path
import sys

root = Path(__file__).parent
args = sys.argv[1:]
if args == ["whoami"]:
    owner = "ou_unrelated" if (root / "wrong-user").exists() else "ou_fixture_owner"
    print(json.dumps({"brand": "feishu", "identity": "user", "available": True,
                      "onBehalfOf": {"openId": owner}}))
    sys.exit(0)
if args[:5] != ["api", "GET", "/open-apis/im/v1/messages", "--as", "user"]:
    sys.exit(1)  # Scanner operations have no data in this fixture.
params = json.loads(args[args.index("--params") + 1])
assert params["page_size"] == "20"
container = params["container_id"]
assert container in ("oc_board", "omt_preview")
if (root / "deny-source").exists():
    print(json.dumps({"ok": False, "identity": "user", "error": {"code": 99991679}}), file=sys.stderr)
    sys.exit(1)
if (root / "offline-source").exists():
    sys.exit(1)

def message(mid, text, **extra):
    return {"chat_id": "oc_board", "message_id": mid, "create_time": "1700000000000",
            "sender": {"id": "ou_engineer", "id_type": "open_id", "sender_name": "示例同事"},
            "msg_type": "text", "body": {"content": json.dumps({"text": text})}, **extra}

token = None
if container == "omt_preview":
    assert params["container_id_type"] == "thread"
    rows = [message("om_reply", "客户端预览走 Lynx iOS 渲染路径", thread_id=container,
                    parent_id="om_root", quoted_message_id="om_comparison", thread_message_position=2)]
elif params.get("page_token"):
    assert params["page_token"] == "provider-page-two"
    rows = [message("om_root", "预览链路对照", thread_id="omt_preview")]
else:
    assert params["container_id_type"] == "chat"
    rows = [message("om_unrelated", "UNRELATED PAGE CONTENT"),
            message("om_foreign", "foreign", chat_id="oc_other")]
    token = "provider-page-two"
print(json.dumps({"ok": True, "identity": "user",
                  "data": {"items": rows, "has_more": bool(token), "page_token": token}}))
