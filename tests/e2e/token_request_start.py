"""Use the real Server and public CLI on 184 isolated pre-63 ephemeral requests.

Generate the input with the Rust test feishu_legacy_request_start_fixture and
TEND_REQUEST_START_FIXTURE_DB set to a new absolute path.
"""
import argparse
from datetime import datetime, timedelta, timezone
from decimal import Decimal
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile

from chat import server, wait_for


def run(args, root):
    db = root / "server.sqlite"
    shutil.copyfile(args.fixture, db)
    env = {**os.environ, "TEND_TOKEN": "isolated-request-start", "CODEX_HOME": str(root / "codex")}

    def ledger():
        with sqlite3.connect(db) as conn:
            rows = conn.execute("SELECT thread,turn,response,meter,conflict,shadowed "
                                "FROM token_agent_requests ORDER BY thread,turn,response")
            return [(thread, turn, response, json.loads(meter), conflict, shadowed)
                    for thread, turn, response, meter, conflict, shadowed in rows]

    original = ledger()
    assert len(original) == 184 and all("occurrence" not in row[3] for row in original)
    starts = datetime(2026, 11, 23, 16, tzinfo=timezone.utc)

    def milliseconds(value):
        return int(value.timestamp()) * 1_000 + value.microsecond // 1_000

    def verify_totals(value, per_model):
        models = {row["model"]: row for row in value["models"]}
        assert set(models) == {"gpt-6.2-sol", "gpt-6.2-astra"}, value
        assert value["reported_requests"] == 2 * per_model, value
        assert value["total_tokens"]["tokens"] == str(2_000 * per_model), value
        for model, rate in (("gpt-6.2-sol", "0.002"), ("gpt-6.2-astra", "0.008")):
            row = models[model]
            assert row["reported_requests"] == per_model, row
            assert row["total_tokens"]["tokens"] == str(1_000 * per_model), row
            assert Decimal(row["estimate"]["usd"]) == Decimal(rate) * per_model, row
        assert Decimal(value["estimate"]["usd"]) == Decimal("0.01") * per_model, value

    with server(args.server, root, env) as address:
        def cli(*words):
            completed = subprocess.run([args.cli, "token-usage", *words],
                                       env={**env, "TEND_URL": f"http://{address}"},
                                       check=True, capture_output=True, text=True, timeout=15)
            return json.loads(completed.stdout)

        def day(index, *, at_start=False):
            cutoff = starts + timedelta(days=index + int(not at_start))
            if not at_start:
                cutoff -= timedelta(milliseconds=1)
            return cli("overview", "--range", "today", "--time-zone", "Asia/Shanghai",
                       "--as-of", str(milliseconds(cutoff)))

        # Starting the new Server alone must not reconcile historical data.
        assert ledger() == original
        initial = cli("overview")
        verify_totals(initial["total"], 92)
        for day_index in range(4):
            assert day(day_index)["total"]["reported_requests"] == 0

        for job_id in ("ephemeral-reconcile", "ephemeral-reconcile", "ephemeral-rescan"):
            cli("backfill", "--all", "--job", job_id)
            status = wait_for(lambda: cli("status", job_id),
                              lambda result: result["state"].startswith("finished"))
            assert status["server"] == [{
                "source": "feishu", "state": "gap", "detail": "ephemeral_no_history_time_reconciled",
                "attempts": 184, "native_keys": 0,
            }], status
            for day_index in range(4):
                page = day(day_index)
                assert page["window"]["starts_at"] == milliseconds(starts + timedelta(days=day_index)), page
                verify_totals(page["total"], 23)
                verify_totals(next(row["usage"] for row in page["sources"] if row["source"] == "feishu"), 23)
                assert day(day_index, at_start=True)["total"]["reported_requests"] == 0
            for day_index in (-1, 4):
                assert day(day_index)["total"]["reported_requests"] == 0
            assert cli("overview") == initial

        for thread, _, _, meter, _, _ in (fixed := ledger()):
            _, day_index, slot = thread.split("-")
            delta = timedelta(days=int(day_index), seconds=int(slot) * 1_919)
            assert meter.pop("occurrence") == {
                "millis": milliseconds(starts + delta), "native": False,
                "start_source": "feishu_ephemeral_process_start",
            }
        assert fixed == original, "only the occurrence evidence may change"
        cli("rebuild", "--all")
        assert cli("overview") == initial
        for day_index in range(4):
            verify_totals(day(day_index)["total"], 23)
    print("PASS 184 ephemeral requests reconciled through public CLI across four UTC+8 days, with identical ledger counts, models and pricing")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "fixture"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-request-start-") as temp:
        run(parser.parse_args(), Path(temp))
