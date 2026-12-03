"""Verify the real Feishu supervisor and Server log with a local CLI fixture."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from chat import server, wait_for
from web_session import call


PREFIX = b"Feishu CLI failure "


def failures(stderr):
    return [line for line in stderr.splitlines() if line.startswith(PREFIX)]


def run(binary, root):
    fixture = root / "feishu"

    def script(body):
        fixture.write_text("#!/bin/sh\n" + body)
        fixture.chmod(0o700)

    def supervise(*args, limit=3000, diagnose=True):
        flags = ["--tend-feishu-failure-diagnostics"] if diagnose else []
        return subprocess.run(
            [binary, "--internal-feishu-provider", str(limit), "10", fixture, *flags, *args],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=6,
        )

    script(
        "printf 'network is unreachable\nAuthorization: Bearer fixture-secret\n' >&2\n"
        "printf 'app_secret=fixture-app-secret\n' >&2\n"
        "printf 'stdout permission denied fixture-private-content'\n"
        "head -c 1048576 /dev/zero >&2\n"
        "exit 42\n"
    )
    args = ("api", "GET", "/open-apis/im/v1/messages/fixture-private-id/resources/x")
    result = supervise(*args)
    assert result.returncode != 0 and result.stdout == b"\x01", result
    assert failures(result.stderr) == [
        PREFIX + b'operation=api.GET.messages.resources phase=exit exit_code=42 '
        b'stderr_truncated=true stderr="network is unreachable"'
    ], result
    assert b"fixture-" not in result.stderr, result
    quiet = supervise(*args, diagnose=False)
    assert quiet.returncode != 0 and not failures(quiet.stderr), quiet

    # Exercise the real Server caller too. Its existing API projection remains generic.
    config = root / "feishu.json"
    config.write_text(json.dumps({"owner_open_id": "ou_fixture", "cli": str(fixture)}))
    (root / "codex").mkdir()
    token = "fixture-server"
    env = {**os.environ, "TEND_TOKEN": token, "CODEX_HOME": str(root / "codex")}
    log = root / "server.log"
    headers = {"Authorization": f"Bearer {token}"}
    with server(binary, root, env, feishu_config=config, log_file=log) as address:
        logged = wait_for(lambda: failures(log.read_bytes()), bool)
        assert logged == [
            PREFIX + b'operation=whoami phase=exit exit_code=42 '
            b'stderr_truncated=true stderr="network is unreachable"'
        ], logged
        response = call(address, "GET", "/api/v1/feishu-suggestions", headers)
        assert response[0] == 200, response
        assert all(text not in str(response) for text in
                   ("network is unreachable", "exit_code", "fixture-secret")), response
        assert b"fixture-app-secret" not in log.read_bytes()

    script("kill -TERM $$\n")
    result = supervise("whoami")
    assert result.returncode != 0 and result.stdout == b"\x01", result
    assert failures(result.stderr) == [
        PREFIX + b'operation=whoami phase=exit signal=15 stderr_truncated=false stderr="[empty]"'
    ], result

    edit = "--tend-feishu-edit-error-code"
    membership = "--tend-membership-error-code"
    for flag, identity, code in [(edit, "bot", 230075), (membership, "user", 232006)]:
        envelope = {"ok": False, "identity": identity, "error": {"code": code}}
        full = json.dumps({**envelope, "private": "fixture-private-content",
                           "error": {"code": code, "message": "request failed fixture-secret"}})
        for redirect in ("", " >&2"):
            script(f"printf '%s' '{full}'{redirect}\nexit 7\n")
            result = supervise(flag, *args)
            assert result.returncode == 0 and result.stdout[:1] == b"\x01", result
            assert json.loads(result.stdout[1:]) == envelope, result
            expected = b"request failed" if redirect else b"[empty]"
            assert failures(result.stderr) == [
                PREFIX + b"operation=api.GET.messages.resources phase=exit exit_code=7 "
                b'stderr_truncated=false stderr="' + expected + b'"'
            ], result
        script(f"printf '%s' '{full}' >&2\nhead -c 131072 /dev/zero >&2\nexit 7\n")
        result = supervise(flag, *args)
        assert result.returncode != 0 and result.stdout == b"\x01", result
        assert b"stderr_truncated=true" in failures(result.stderr)[0], result
        script(f"printf 'unexpected stdout'; printf '%s' '{full}' >&2\nexit 7\n")
        result = supervise(flag, *args)
        assert result.returncode != 0 and result.stdout == b"\x01", result

    script("printf 'request failed fixture-secret' >&2\nprintf 'success'\n")
    result = supervise(edit, *args)
    assert (result.returncode, result.stdout, result.stderr) == (0, b"\x01success", b""), result

    for body, phase in [
        ("exec 1>&- 2>&-; exec sleep 30", b"wait_exit"),
        ("exec 1>&-; sleep 30 & exit 0", b"read_output"),  # only a descendant owns stderr
        ("exec cat /dev/zero >&2", b"read_output"),
    ]:
        script(f"printf 'connection refused: fixture-secret\n' >&2\n{body}\n")
        result = supervise("whoami", limit=600)
        assert result.returncode != 0 and result.stdout == b"\x01", result
        assert len(lines := failures(result.stderr)) == 1, result
        assert b"operation=whoami phase=" + phase + b" timeout_ms=600 " in lines[0], result
        assert lines[0].endswith(b'stderr="connection refused"'), result
        assert b"fixture-secret" not in result.stderr, result
    print("PASS Feishu CLI failure diagnostics, structured errors, and bounded process lifetime")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda p: Path(p).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="feishu-cli-diagnostics-") as directory:
        run(args.server, Path(directory))
