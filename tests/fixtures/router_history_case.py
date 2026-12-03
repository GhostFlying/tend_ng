"""Fixed Router choices for the isolated cross-session history exercise."""
import json

PLAN_REQUEST = "比较两条实施路线，给我一份可供后续采用的迁移方案。"
CONCLUSION = "结论：采用路线乙，只将归档副本切换为分块索引。"
PLAN = "迁移方案\n" + "核对两份样例的分块边界及重复项。\n" * 100 + CONCLUSION
FOLLOW = "按刚才那个做"
FILLER = "补充记录 "
PRIVATE = "private-boundary-marker"


def answer(root, text, context, thread, tool, hold):
    if text == PLAN_REQUEST:
        return PLAN
    if text.startswith(FILLER):
        if not (root / "legacy-phase").exists():
            assert PLAN not in context and CONCLUSION not in context
        return "已记录。"
    assert text == FOLLOW, text
    launch = json.loads((root / f"launch-{thread}.json").read_text())
    assert any(t["name"] == "tend_read_chat_history" for t in launch["dynamicTools"])
    assert "read the relevant complete originals by message_id" in launch["developerInstructions"]
    assert CONCLUSION not in context and PLAN_REQUEST not in context
    (root / "lookup-started").touch()
    hold("boundaries.json")
    boundaries = json.loads((root / "boundaries.json").read_text())
    history = "tend_read_chat_history"
    assert not tool(history, {"keyword": PRIVATE, "before": 2**60})["messages"]
    for message in boundaries["hidden"]:
        tool(history, {"message_id": message}, success=False)
    tool(history, {"chat_id": "another"}, success=False)
    seen = []
    page = tool(history, {})
    assert page["next_before"] is not None
    while True:
        seen.extend(m["id"] for m in page["messages"])
        if page["next_before"] is None:
            break
        page = tool(history, {"before": page["next_before"]})
    assert len(seen) == len(set(seen))
    assert set(seen).isdisjoint(boundaries["hidden"])
    [hit] = tool(history, {"keyword": "路线乙"})["messages"]
    assert "路线乙" not in hit["preview"] and hit["id"] in seen
    plan = tool(history, {"message_id":hit["id"]})["message"]
    assert plan["text"] == PLAN and plan["author"] == "router"
    request = tool(history, {"message_id":plan["reply_to"]})["message"]
    assert request["text"] == PLAN_REQUEST and request["channel_origin"] == "web"
    assert [file["id"] for file in request["artifacts"]] == [boundaries["upload"]]
    for message, channel in boundaries["channels"].items():
        row = tool(history, {"message_id":message})["message"]
        assert row["channel_origin"] == channel and row["author"] == "user"
    work = {"title":"落实已选迁移方案", "objective":plan["text"].splitlines()[-1],
            "category":"implementation", "repo_ids":[]}
    receipt = tool("tend_dispatch_issue", work)
    assert tool("tend_dispatch_issue", work) == receipt
    return "TEND_NO_UPDATE"
