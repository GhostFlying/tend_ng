"""Check the main Router's public launch configuration through a real dispatch and directory."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

from chat import server, wait_for
from issue_chat import WEB
from main_chat_channels import api


def check(binary, root, launcher_id, web):
    env = {**os.environ, "TEND_TOKEN": "fixture-local", "CODEX_HOME": str(root / "codex")}
    # A shared model on both launchers catches model-name based attribution.
    model, effort = "deepseek-v4.1-flash", "high"
    with server(binary, root, env, web_dir=WEB / "dist" if web else None, router_name="Tend",
                router_model=model, router_effort=effort, router_app_server_id=launcher_id) as addr:
        config = dict(model=model, reasoning_effort=effort)
        if launcher_id:
            config["app_server"] = launcher_id
        assert api(addr, "/api/v1/agents")["router"] == dict(config, id="router", name="Tend")
        path = "/api/v1/chats/main/messages"
        source = api(addr, path, {"operation_id": "record-issue", "text": "先记下稍后整理发布说明。"})["message_id"]
        record = wait_for(lambda: next(m for m in api(addr, path)["messages"] if m["id"] == source),
                          lambda m: m["router_state"] == "completed")
        [number] = record["issue_numbers"]
        issue = f"/api/v1/issues/{number}"
        [dispatch] = api(addr, issue + "/messages?timeline=activity")["messages"]
        expected = dict(kind="router", name="Tend", current=dict(config, category="router"))
        assert dispatch["agent_preview"] == expected
        assert api(addr, issue + "/overview?agent_roster=1")["agent_roster"]["router"] == expected
        if web:
            subprocess.run(["node", WEB / "tests/router-launcher.mjs", str(number), dispatch["id"], "Tend",
                            launcher_id or "app-server", model, effort], env={**env, "TEND_URL": f"http://{addr}"},
                           check=True, timeout=45)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--web", action="store_true")
    args = parser.parse_args()
    for launcher in (None, "ark"):
        with tempfile.TemporaryDirectory(prefix="tend-router-launcher-") as temp:
            check(args.server, Path(temp), launcher, args.web)
    print("PASS default and named Router directory, dispatch preview and live roster")
