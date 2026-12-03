"""SQLite helpers for disposable end-to-end fixtures."""
import sqlite3


def sql(db, statement, *params):
    with sqlite3.connect(db, timeout=5) as connection:
        return connection.execute(statement, params).fetchall()
