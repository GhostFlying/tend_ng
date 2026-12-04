"""A legacy native thread, one main timeline, and a queued cross-channel follow-up."""
import argparse
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile

from fixture_sql import register_full_runner
from chat import server, wait_for
from main_chat_channels import Channels, FIXTURES, api, eventually, telegram
# The App Server's fixed replies and the scenario share the exact synthetic originals.
import router_history_case as sample


def exercise(args, root, tg):
    bridge = Channels(root, tg)
    env = {**os.environ, "TEND_TOKEN":"fixture-local", "TEND_ROUTER_CREDENTIAL_HEADERS":"X-Fixture-Private", "CODEX_HOME":str(root/"home")}
    pid = root/"server.pid"
    opts = dict(router_fixture=FIXTURES / "router_feedback_app_server.py", main_channels_config=bridge.file,
                pid_file=pid)
    path = "/api/v1/chats/main/messages"
    settings = root/"history-settings.json"
    config = {"model":"fixture-model", "model_provider":"fixture", "model_reasoning_effort":"low",
              "features":{"network_proxy":None}, "agents":{"enabled":False}}
    settings.write_text(json.dumps(config))
    def sql(query, *params):
        with sqlite3.connect(root/"server.sqlite") as db:
            return db.execute(query, params).fetchall()
    def cli(*words):
        return json.loads(subprocess.check_output([args.cli,*words],env={**env,"TEND_URL":f"http://{addr}"},timeout=8))
    def send(text):
        return cli("chat","send","main",text)["message_id"]
    def settled(mid):
        [(thread,)] = eventually(lambda: sql("""SELECT a.thread_id FROM router_inputs i
          JOIN router_attempts a ON a.seq=i.seq JOIN chat_messages m ON m.seq=i.message_seq
          WHERE i.outcome='completed' AND m.id=? ORDER BY a.number DESC LIMIT 1""",mid))
        return thread
    def message_id(text):
        return eventually(lambda: sql("SELECT id FROM chat_messages WHERE text=?",text))[0][0]
    def reload(config):
        start = logs.stat().st_size
        settings.write_text(json.dumps(config))
        os.kill(int(pid.read_text()),signal.SIGHUP)
        # The server writes this line only after accepting/rejecting the candidate.
        expected = "Main Router configuration reloaded" if config else "Main Router reload failed"
        wait_for(lambda: expected.encode() in logs.read_bytes()[start:], bool)
    (root/"legacy-phase").touch()
    case = json.loads((FIXTURES/"router_feedback.json").read_text())
    with server(args.baseline_server or args.server,root,env,legacy_server=bool(args.baseline_server),**opts) as addr:
        register_full_runner(root/"server.sqlite", ["lynx"], {"investigation": [], "implementation": []})
        f = root/"scope.txt"
        f.write_text("人工核对分块边界")
        upload = cli("chat","upload","main",str(f))["id"]
        original = api(addr,path,{"operation_id":"web-plan","text":sample.PLAN_REQUEST,
                                  "attachment_ids":[upload]},client="web")["message_id"]
        old = settled(original)
        cli_note = send(sample.FILLER+"CLI")
        settled(cli_note)
        feishu_text = sample.FILLER+"飞书"
        bridge.feishu_input("om_note",{"text":feishu_text})
        feishu_note = message_id(feishu_text)
        settled(feishu_note)
        telegram_text = sample.FILLER+"Telegram"
        tg.input(40,text=telegram_text)
        telegram_note = message_id(telegram_text)
        settled(telegram_note)
        for i in range(7):
            settled(send(sample.FILLER+str(i)))
        active = send(case["dispatch_request"])
        eventually((root/"dispatch-held").exists)
        tg.input(41,text=sample.FOLLOW)
        follow = message_id(sample.FOLLOW)
        assert not sql("SELECT i.outcome FROM router_inputs i JOIN chat_messages m ON m.seq=i.message_seq WHERE m.id=? AND i.outcome IS NOT NULL",follow)
        if not args.baseline_server:
            sql("DELETE FROM router_session_bindings WHERE thread_id=?", old)
    (root/"release-dispatch").touch()
    (root/"legacy-phase").unlink()

    # Real recovery of the old accepted dispatch after a lost terminal response.
    # The queued user's turn must be able to find a much earlier complete answer.
    logs = root/"reload.log"
    with server(args.server,root,env,**opts,log_file=logs) as addr:
        assert settled(active) != old
        eventually((root/"lookup-started").exists)
        future = send(sample.FILLER+sample.PRIVATE)
        private = "private-chat-message"
        sql("INSERT INTO archived_chats(chat_id) VALUES('private-archive')")
        sql("INSERT INTO chat_messages(id,chat_id,text) VALUES(?,'private-archive',?)", private, sample.PRIVATE)
        receipt = json.loads((root/"dispatch-held").read_text())
        issue_note = cli("issue","message",receipt["issue_id"],sample.PRIVATE)["message_id"]
        config["model_reasoning_effort"] = "high"
        reload(config)
        (root/"boundaries.json").write_text(json.dumps({
            "hidden":[follow,future,private,issue_note], "upload":upload,
            "channels":{cli_note:"cli",feishu_note:"feishu",telegram_note:"telegram"},
        }))
        before_reload, after_reload = settled(follow), settled(future)
        assert old != before_reload != after_reload
        assert sql("""SELECT w.objective FROM issues w JOIN chat_messages m ON m.seq=w.source_seq
                      WHERE m.id=?""",follow) == [(sample.CONCLUSION,)]
        assert sql("SELECT count(*) FROM issues") == [(2,)]  # one old dispatch, one follow-up
        assert sql("SELECT count(*) FROM router_chat_feedback WHERE issue_id=?",receipt["issue_id"]) == [(1,)]
        assert sql("SELECT count(*) FROM tasks") == [(2,)]
        reload(dict(reversed(list(config.items()))))
        assert settled(send(sample.FILLER+"等效 reload")) == after_reload
        reload(None)
        assert settled(send(sample.FILLER+"失败后")) == after_reload
        # Static instructions alone change, and are frozen before the file is replaced again.
        base = root/"instructions.txt"
        base.write_text("Frozen base prompt v2")
        config["model_instructions_file"] = str(base)
        reload(config)
        base.write_text("Unloaded replacement")
        after_prompt = settled(send(sample.FILLER+"静态指引"))
        assert after_prompt != after_reload
        assert json.loads((root/f"launch-{after_prompt}.json").read_text())["baseInstructions"] == "Frozen base prompt v2"
        base.write_text("Frozen base prompt v2")
    with server(args.server,root,env,**opts,log_file=logs) as addr:
        assert settled(send(sample.FILLER+"等效重启")) == after_prompt
        tool = {"name":"lookup","description":"Read an original","inputSchema":{"type":"object"}}
        tool_file = root/"tool-contract.json"
        tool_file.write_text(json.dumps(tool))
        config["mcp_servers"] = {"fixture-mcp":{}}
        reload(config)
        tool_v1 = settled(send(sample.FILLER+"工具上线"))
        tool["description"] = "Read an original with its channel"
        tool_file.write_text(json.dumps(tool))
        reload(config)
        tool_v2 = settled(send(sample.FILLER+"只改工具契约"))
        assert after_prompt != tool_v1 != tool_v2
        config["agents"]["enabled"] = True
        reload(config)
        agents_enabled = settled(send(sample.FILLER+"启用原生 Agent"))
        assert agents_enabled != tool_v2
        params = json.loads((root/f"launch-{agents_enabled}.json").read_text())
        assert params["config"]["agents"]["enabled"] is True
        assert "network_proxy" not in params["config"].get("features", {})
        provider = {"name":"Fixture", "base_url":"https://example.test/v1?api-version=1&key=synthetic"}
        config["model_providers"] = {"fixture":provider}
        reload(config)
        endpoint_v1 = settled(send(sample.FILLER+"固定 provider"))
        provider["base_url"] = "https://example.test/v1?key=rotated&api-version=1"
        reload(config)
        assert settled(send(sample.FILLER+"更新凭据")) == endpoint_v1
        provider["base_url"] = "https://example.test/v1?api-version=2&key=rotated"
        reload(config)
        assert settled(send(sample.FILLER+"更新 provider 协议")) != endpoint_v1
        provider["http_headers"] = {"X-Review-Upstream":"one", "Authorization":"Bearer synthetic-one", "X-Fixture-Private":"synthetic-old"}
        reload(config)
        header_v1 = settled(send(sample.FILLER+"路由头"))
        provider["http_headers"]["X-Fixture-Private"] = "synthetic-new"
        provider["http_headers"]["Authorization"] = "Bearer synthetic-two"
        reload(config)
        assert settled(send(sample.FILLER+"轮换授权头")) == header_v1
        provider["http_headers"]["X-Review-Upstream"] = "two"
        reload(config)
        assert settled(send(sample.FILLER+"只改路由头")) != header_v1
        for marker in ("dispatch-held","release-dispatch"):
            (root/marker).unlink()
        interrupted = send(case["dispatch_request"])
        eventually((root/"dispatch-held").exists)
    (root/"release-dispatch").touch()
    settings.write_text(json.dumps({**config,"sqlite_home":str(root/"other-store")}))
    with server(args.server,root,env,**opts,log_file=logs) as addr:
        wait_for(lambda: "cannot reconcile this attempt on a different Router backend" in logs.read_text(), bool)
        assert sql("""SELECT a.number FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq
                    JOIN chat_messages m ON m.seq=i.message_seq WHERE m.id=?""",interrupted) == [(1,)]
        reload(config)
        settled(interrupted)
        assert sql("SELECT count(*) FROM issues") == [(3,)]



if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server","cli","--baseline-server"):
        parser.add_argument(arg,type=lambda v:Path(v).resolve())
    args=parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-router-history-") as temp, telegram() as tg:
        exercise(args, Path(temp), tg)
    print("PASS bounded Main Chat history, cross-channel legacy recovery, reload and thread reuse")
