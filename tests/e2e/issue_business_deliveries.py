"""Verify the mixed delivery timeline against a real Server and Web build."""
import argparse
import gzip
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import subprocess
import tempfile

from chat import server
from issue_chat import WEB
from issue_review_receipts import FIRST, SECOND, run_records, sync_body



def exercise(binary, screenshots, web):
    with tempfile.TemporaryDirectory(prefix="tend-business-deliveries-") as temp:
        root = Path(temp)
        home = root / "fixture-codex"
        home.mkdir()
        token = "isolated-business-delivery-fixture"
        env = {**os.environ, "CODEX_HOME": str(home), "TEND_TOKEN": token}

        def api(address, path, body=None, status=200):
            with closing(HTTPConnection(address, timeout=5)) as connection:
                connection.request("GET" if body is None else "POST", "/api/v1/" + path,
                                   None if body is None else json.dumps(body), {
                                       "Authorization": f"Bearer {token}", "Content-Type": "application/json",
                                   })
                with connection.getresponse() as response:
                    result = json.load(response)
                    assert response.status == status, (path, response.status, result)
                    return result

        config = dict(github_cli="/bin/false", codebase_cli="/bin/false")
        fixture = Path(__file__).resolve().parents[1] / "fixtures" / "server-v97" / "issue_business_deliveries.sqlite.gz"
        (root / "server.sqlite").write_bytes(gzip.decompress(fixture.read_bytes()))

        with server(binary, root, env, web_dir=WEB / "dist" if web else None, **config) as address:
            def get(path):
                return api(address, path)

            def sync(*records):
                result = api(address, "runners/fixture/sync", sync_body(*records))
                assert result.get("confirmed_runs", []) == [item["data"]["event_id"] for item in records], result
                return result

            def page(issue, before=None):
                suffix = f"&before={before}" if before is not None else ""
                return get(f"issues/{issue}/messages?timeline=deliveries{suffix}")

            def collect(issue):
                data = page(issue)
                rows = data["delivery_entries"][:]
                cursor = data["next_before"]
                while cursor is not None:
                    part = page(issue, cursor)
                    rows[:0] = part["delivery_entries"]
                    cursor = part["next_before"]
                assert [r["seq"] for r in rows] == sorted({r["seq"] for r in rows})
                return rows

            def mr_comment(rows, body):
                [row] = [item for item in rows if item["event"]
                         and item["event"]["fact"].get("comment", {}).get("body") == body]
                return row

            alias = get("issues/aliases-root/deliveries/message/alias-message-35")
            assert alias["message_id"] == "original-alias"
            assert get("issues/alias-child-1/deliveries/message/alias-message-35")["message_id"] is None
            alias_page = page("aliases-root")
            [alias_row] = [entry for entry in alias_page["delivery_entries"]
                           if entry["message_id"] == "original-alias"]
            assert len(alias_page["delivery_entries"]) == 3 and alias_page["next_before"] is None
            assert "alias-message-2" in alias_row["aliases"]
            assert {"alias-message-7", "alias-message-35"}.isdisjoint(alias_row["aliases"])
            assert {m["reply_to"] for m in alias_page["messages"] if m["reply_to"]} == {
                "alias-message-2", "alias-message-7"}
            approval = collect("approval-history")
            assert [(entry["message_id"], entry["approval"] is not None) for entry in approval] == [
                ("approval-before", False), (None, True), ("approval-after", False)]
            [review] = [row for row in collect("mixed-child") if row["message_id"] == "mixed-review-request"]
            for scope in ("mixed-child","mixed-review"):
                entries=get(f"issues/{scope}/messages?timeline=activity")["delivery_entries"]
                [request] = [r for r in entries if r["message_id"]=="mixed-review-request"]
                assert request["event"]["fact"]["candidate"]=="fixture"
                assert request["event"]["fact"]["scope"]=="复核交付材料"
            assert review["message_in_scope"] is False
            api(address, "issues/mixed-child/messages",
                {"operation_id": "x-review", "text": "Out of scope", "reply_to": "mixed-review-request"},
                status=404)

            def operate(name, action):
                payload = {"operation_id": name, "assignment_id": "mixed-child-claim",
                           "run_id": "mixed-child-verify", "action": action}
                result = api(address, "runners/fixture/sync", sync_body({"kind": "operation", "data": payload}))
                assert result["confirmed_operations"] == [name], result

            child_start, child_stop = run_records("mixed-child", "verify", [])
            sync(child_start)
            operate("mixed-attention", {"kind": "ask_attention", "request": {"question": "离线启动已核对。请确认是否将缺少缓存时的提示列入发布说明？"}})
            operate("mixed-close", {"kind": "close_issue", "summary": "离线启动复核完成。两种缓存状态均已记录。"})
            sync(child_stop)
            sync(*run_records("mixed", "received", ["mixed-ci", "mixed-attention"]))
            mixed = {row["event"]["kind"]: row for row in collect("mixed")
                     if row["event"] and row["event"]["kind"] in ("attention_requested", "issue_closed")}
            assert mixed["attention_requested"]["receipts"]["receipts"][0]["state"] == "received"
            assert mixed["issue_closed"]["receipts"]["receipts"][0]["state"] == "delayed"

            row = mr_comment(collect("parent"), FIRST)
            seq = row["seq"]
            assert row["recorded_ms"] is None  # no fabricated historic intake clock
            assert {r["state"] for r in row["receipts"]["receipts"]} == {"queued"}
            assert len(row["receipts"]["receipts"]) == 2
            assert "Observed only" not in json.dumps(collect("parent"), ensure_ascii=False)
            assert page("parent")["next_before"] is not None
            assert "historical" in [item["message_id"] for item in collect("parent")]
            assert page("child")["short_number"] != page("parent")["short_number"]
            assert len(mr_comment(collect("child"), FIRST)["receipts"]["receipts"]) == 1
            api(address, f"issues/evidence/deliveries/batch/parent-first", status=404)

            parent_run = run_records("parent", "merged", ["parent-first", "parent-second"])
            sync(*parent_run)
            sync(*parent_run)  # replay on the same receipt path
            late = get(f"issues/parent/deliveries/{seq}")["receipts"]
            assert [(r["id"],r["state"],r["agent_name"]) for r in late] == [
                ("parent-first", "received", "Laurel"), ("child-first", "queued", None)]
            assert late[0]["received_ms"] and late[0]["run_id"] == "parent-merged"
            assert mr_comment(collect("parent"), FIRST)["seq"] == seq

            body = {"operation_id": "native-message", "text": "请核对首次启动的离线提示。"}
            posted = api(address, "issues/child/messages", body)
            assert api(address, "issues/child/messages", body) == posted
            [message] = [r for r in page("parent")["delivery_entries"] if r["message_id"] == posted["message_id"]]
            assert [r["state"] for r in message["receipts"]["receipts"]] == ["queued"]
            inbox = sync()["inputs"]
            input_id = next(item["input_id"] for item in inbox if item.get("message", {}).get("id") == posted["message_id"])
            followup = run_records("child", "confirmed", ["child-first", "child-second", input_id])
            browser_env = {
                **env, "TEND_URL": f"http://{address}", "TEND_TOKEN": token,
                "TEND_PARENT": str(page("parent")["short_number"]),
                "TEND_SOURCE_ENTRY": str(seq),
                "TEND_OTHER_ENTRY": str(mr_comment(collect("parent"), SECOND)["seq"]),
                "TEND_SYNC_BODY": json.dumps(sync_body(*followup)),
                "TEND_NATIVE_MESSAGE": posted["message_id"],
                "TEND_MIXED": str(page("mixed")["short_number"]),
                "TEND_MIXED_AUTHOR": str(page("mixed-child")["short_number"]),
                "TEND_ALIASES": str(page("aliases-root")["short_number"]),
            }
            if screenshots:
                browser_env["TEND_MIXED_SCREENSHOTS"] = str(screenshots)
            if web:
                subprocess.run(["node", WEB / "tests/issue-business-deliveries.mjs"],
                               env=browser_env, check=True, timeout=110)
            else:
                sync(*followup)

            activity = get("issues/child/messages?timeline=activity")["delivery_entries"]
            assert sum((r["event"] or {}).get("fact",{}).get("input")==input_id and
                       r["event"]["fact"]["type"]=="received" for r in activity)==1
            final = get(f"issues/parent/deliveries/{seq}")["receipts"]
            assert [(r["id"],r["state"],r["agent_name"]) for r in final] == [
                ("parent-first", "received", "Laurel"), ("child-first", "received", "Cedar")]
            [discussion] = [r for r in collect("parent") if r["message_id"] == "discussion-only"]
            assert discussion["receipts"]["receipts"] == []
            [message] = [r for r in collect("parent") if r["message_id"] == posted["message_id"]]
            assert message["receipts"]["receipts"][0]["run_id"] == "child-confirmed"
            assert len([r for r in collect("parent") if r["seq"] == seq]) == 1
    print("PASS persisted history, mixed paging, subtree filtering, real HTTP queue, exact Run and replay receipts")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--screenshots", type=lambda value: Path(value).resolve())
    parser.add_argument("--web", action="store_true")
    args = parser.parse_args()
    exercise(args.server, args.screenshots, args.web)


if __name__ == "__main__":
    main()
