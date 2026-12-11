"""SQLite storage for enrolled devices and short-lived access."""
from contextlib import contextmanager
import sqlite3

SCHEMA = """
CREATE TABLE IF NOT EXISTS devices (
  id TEXT PRIMARY KEY,
  label TEXT NOT NULL,
  mesh_group TEXT NOT NULL UNIQUE,
  mesh_node TEXT UNIQUE,
  setup_hash TEXT UNIQUE,
  setup_expires INTEGER NOT NULL,
  token_hash TEXT UNIQUE,
  disabled INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS requests (
  id INTEGER PRIMARY KEY,
  device TEXT NOT NULL REFERENCES devices(id),
  direction TEXT NOT NULL CHECK(direction IN ('incoming', 'outgoing')),
  note TEXT NOT NULL,
  status TEXT NOT NULL,
  expires INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS grants (
  device TEXT PRIMARY KEY REFERENCES devices(id),
  mode TEXT NOT NULL CHECK(mode IN ('attended', 'timed')),
  expires INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  created INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS shares (
  id TEXT PRIMARY KEY,
  device TEXT NOT NULL REFERENCES devices(id),
  node TEXT NOT NULL,
  expires INTEGER NOT NULL,
  revoked INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS requests_device ON requests(device, status, expires);
CREATE INDEX IF NOT EXISTS shares_device ON shares(device, revoked, expires);
"""


class Store:
    def __init__(self, path):
        self.path = path
        with self.transaction() as db:
            db.executescript(SCHEMA)

    @contextmanager
    def transaction(self):
        db = sqlite3.connect(self.path, timeout=15)
        db.row_factory = sqlite3.Row
        try:
            db.execute("PRAGMA foreign_keys = ON")
            db.execute("BEGIN IMMEDIATE")
            yield db
            db.commit()
        except BaseException:
            db.rollback()
            raise
        finally:
            db.close()


def revoke(db, device):
    db.execute("DELETE FROM grants WHERE device = ?", (device,))
    db.execute("UPDATE shares SET revoked = 1 WHERE device = ?", (device,))
