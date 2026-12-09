"""SQLite is both the queue and the durable no-retry journal."""

import sqlite3
import time
import uuid
from contextlib import contextmanager
from pathlib import Path


class Store:
    def __init__(self, path: Path):
        self.path = path
        with self.connect() as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("""CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY, created REAL NOT NULL, state TEXT NOT NULL,
                png BLOB NOT NULL, detail TEXT NOT NULL DEFAULT '')""")
            db.execute("CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value REAL)")

    @contextmanager
    def connect(self):
        db = sqlite3.connect(self.path, timeout=10)
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA synchronous=FULL")
        try:
            with db:
                yield db
        finally:
            db.close()

    def recover(self):
        with self.connect() as db:
            db.execute(
                "UPDATE jobs SET state='uncertain', detail=? WHERE state='attempting'",
                ("The app stopped during an attempt. Check the paper; this post will not retry.",),
            )
            db.execute(
                "DELETE FROM jobs WHERE state='draft' AND created < ?", (time.time() - 86400,)
            )

    def preview(self, png: bytes) -> str:
        job_id = str(uuid.uuid4())
        with self.connect() as db:
            db.execute(
                "INSERT INTO jobs(id,created,state,png) VALUES(?,?,'draft',?)",
                (job_id, time.time(), png),
            )
        return job_id

    def get(self, job_id):
        with self.connect() as db:
            return db.execute("SELECT * FROM jobs WHERE id=?", (job_id,)).fetchone()

    def submit(self, job_id):
        with self.connect() as db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute("SELECT * FROM jobs WHERE id=?", (job_id,)).fetchone()
            if row is None:
                raise KeyError(job_id)
            if row["state"] == "draft":
                pending = db.execute("SELECT count(*) FROM jobs WHERE state='queued'").fetchone()[0]
                if pending >= 20:
                    raise ValueError("The queue is full. Please wait before sending another post.")
                db.execute(
                    "UPDATE jobs SET state='queued', created=? WHERE id=?", (time.time(), job_id)
                )
        return self.get(job_id)

    def recent(self):
        with self.connect() as db:
            return [
                dict(row)
                for row in db.execute(
                    "SELECT id,created,state,detail FROM jobs WHERE state!='draft' ORDER BY created DESC LIMIT 10"
                )
            ]

    def claim(self, cooldown: float):
        with self.connect() as db:
            db.execute("BEGIN IMMEDIATE")
            last = db.execute("SELECT value FROM settings WHERE key='last_attempt'").fetchone()
            if last and time.time() - last[0] < cooldown:
                return None
            row = db.execute(
                "SELECT * FROM jobs WHERE state='queued' ORDER BY created LIMIT 1"
            ).fetchone()
            if row:
                db.execute("UPDATE jobs SET state='attempting' WHERE id=?", (row["id"],))
                db.execute(
                    "INSERT OR REPLACE INTO settings VALUES('last_attempt',?)", (time.time(),)
                )
        # The transaction is committed before the caller can touch the printer.
        return row

    def finish(self, job_id, state, detail):
        with self.connect() as db:
            db.execute("UPDATE jobs SET state=?,detail=? WHERE id=?", (state, detail, job_id))
            db.execute("INSERT OR REPLACE INTO settings VALUES('last_attempt',?)", (time.time(),))

    def cancel(self, job_id):
        with self.connect() as db:
            return (
                db.execute(
                    "UPDATE jobs SET state='cancelled' WHERE id=? AND state='queued'", (job_id,)
                ).rowcount
                == 1
            )
