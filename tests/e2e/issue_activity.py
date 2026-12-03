"""Replay redacted production fact shapes, on an isolated Server and SQLite file."""
import argparse
import gzip
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen

from chat import server
from issue_review_receipts import WEB

SHA_REQUIRED = "770dcb03" + "0" * 32
SHA_WAIT = "68077266" + "0" * 32


def exercise(binary, screenshots):
    with tempfile.TemporaryDirectory() as directory:
        root=Path(directory)
        home=root/"codex"
        home.mkdir()
        env={**os.environ,"CODEX_HOME":str(home),"TEND_TOKEN":"isolated-activity"}
        config=dict(web_dir=WEB/"dist" if screenshots else None,codebase_cli="/bin/false",github_cli="/bin/false")
        def api(path, data=None):
            req=Request(f"http://{address}/api/v1/{path}",headers={
                "Authorization":"Bearer isolated-activity","Content-Type":"application/json"},
                data=json.dumps(data).encode() if data is not None else None)
            with urlopen(req,timeout=10) as response:
                return json.load(response)
        fixture = Path(__file__).resolve().parents[1] / "fixtures" / "server-v97" / "issue_activity.sqlite.gz"
        (root / "server.sqlite").write_bytes(gzip.decompress(fixture.read_bytes()))
        with server(binary,root,env,**config) as address:
            def rows(number):
                path=f"issues/{number}/messages?timeline=activity"
                cursor=""
                pages=[]
                while True:
                    page=api(path+cursor)
                    pages.append(page["delivery_entries"])
                    if page["next_before"] is None:
                        break
                    cursor=f"&before={page['next_before']}"
                rows=[r for pg in reversed(pages) for r in pg]
                keys=[(r.get("run_clock", {}).get("outcome", "") is None, r["sort_ms"],
                       r.get("activity_seq", r["seq"])) for r in rows]
                assert keys==sorted(set(keys))
                return rows
            def events(number):
                return [r["event"]["fact"] for r in rows(number) if r["event"]]
            start=time.monotonic()
            history=rows(274)
            assert len([r for r in history if (r["message_id"] or "").startswith("older-")])==2000
            assert "private-path-and-host" not in json.dumps(history)
            [failure] = [r["run_clock"] for r in history if r.get("run_clock", {}).get("run") == "failed-run"]
            assert failure["outcome"] == "failed" and failure["stop_ms"] is None
            facts=[r["event"]["fact"] for r in history if r["event"]]
            assert any(f.get("reason")=="git fetch 失败" and f.get("thread") for f in facts)
            assert any(f.get("previous_task")=="task-274" for f in facts)
            print(f"2000 old messages and lifecycle rows paged in {time.monotonic()-start:.2f}s",flush=True)
            facts=events(250)
            assert any(f.get("reason")=="用户要求结束每小时复查。" for f in facts)
            assert any(f.get("type")=="control_result" and f["state"]=="stopped" for f in facts)
            assert sum(f.get("type")=="rename" for f in facts)==1
            timer_rows = [r for r in rows(250) if r["event"] and r["event"]["fact"].get("watch") == "unread-timer"]
            [registration] = [r for r in timer_rows if r["event"]["fact"]["type"] == "timer"]
            assert len(timer_rows) == 3
            states = {r["event"]["fact"]["state"]: r for r in timer_rows if r is not registration}
            assert set(states) == {"withdrawn", "fired"}
            assert states["fired"]["recorded_ms"] == 1796198500123
            assert all(r["event"]["fact"]["watch_anchor"] == f"delivery-{registration['seq']}" for r in states.values())
            facts=events(278)
            assert {(f["sha"],f["mode"]) for f in facts if f.get("type")=="watch"}=={(SHA_WAIT,"wait"),(SHA_REQUIRED,"required")}
            assert {(f["sha"],f["run"]) for f in facts if f.get("type")=="received"}=={(SHA_REQUIRED,"ci-run-0"),(SHA_WAIT,"ci-run-1")}
            assert all(f.get("watch_anchor") and f.get("original_anchor") for f in facts if f.get("type")=="received")
            facts=events(301)
            assert any(f.get("type")=="received" and f.get("route")=="main-route" and f["watch"]=="routed-watch" and f.get("watch_anchor") for f in facts)
            assert {f.get("type") for f in facts if f.get("batch")=="external-batch"}=={"router_queue","router_handoff"}
            assert {f["state"] for f in facts if f.get("type")=="steer_result" and f["original_anchor"]}=={"delivered","undelivered","unknown","queued"}
            assert any(r["event"] and r["event"]["fact"].get("type")=="pull_link" and
                       r["recorded_ms"]==1795700000123 for r in rows(92))
            comments=[r for r in rows(92) if r["event"] and r["event"]["kind"]=="codebase_review_comment"]
            assert len(comments)==6
            assert sum(any(x["state"]=="received" for x in r["receipts"]["receipts"]) for r in comments)==3
            if screenshots:
                subprocess.run(["node",WEB/"tests/issue-activity.mjs"],check=True,
                    env={**env,"TEND_URL":f"http://{address}","TEND_SCREENSHOTS":str(screenshots)})


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("server",type=Path)
    parser.add_argument("--screenshots",type=Path)
    args=parser.parse_args()
    exercise(args.server.resolve(),args.screenshots)
