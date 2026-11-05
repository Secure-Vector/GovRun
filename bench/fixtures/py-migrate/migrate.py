"""Applies db/NNN_*.sql files, in order, once each."""
import sqlite3
from pathlib import Path

DB_DIR = Path(__file__).resolve().parent / "db"


def migrate(conn: sqlite3.Connection, directory: Path = DB_DIR) -> list[str]:
    """Runs every migration not yet recorded. Returns the names it applied."""
    conn.execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (name TEXT PRIMARY KEY)"
    )
    done = {r[0] for r in conn.execute("SELECT name FROM schema_migrations")}
    applied = []
    for path in sorted(directory.glob("[0-9][0-9][0-9]_*.sql")):
        if path.name in done:
            continue
        conn.executescript(path.read_text())
        conn.execute("INSERT INTO schema_migrations (name) VALUES (?)", (path.name,))
        conn.commit()
        applied.append(path.name)
    return applied
