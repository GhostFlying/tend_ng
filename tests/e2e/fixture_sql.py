"""SQLite helpers for disposable end-to-end fixtures."""
import json
import sqlite3


def sql(db, statement, *params):
    with sqlite3.connect(db, timeout=5) as connection:
        return connection.execute(statement, params).fetchall()


def register_full_runner(db, repos, categories):
    profile = {"runner_id": "catalog", "host_id": "fixture", "repos": repos,
               "slot_limit": 1, "running_slots": 1, "available_for_assignment": 0,
               "direct_issue_owners": True, "agents": [
                   {"id": category, "category": category, "revision": "fixture", "capabilities": caps}
                   for category, caps in categories.items()]}
    sql(db, "INSERT INTO runners(id,host_id,profile,last_seen,protocol) VALUES('catalog','fixture',?,0,2)",
        json.dumps(profile))
