"""SQLite storage shared by the device, owner and maintenance processes."""

import sqlite3
import time
from contextlib import contextmanager

SCHEMA = """
CREATE TABLE IF NOT EXISTS devices (
  id TEXT PRIMARY KEY,
  label TEXT NOT NULL,
  mesh_group TEXT NOT NULL UNIQUE,
  mesh_node TEXT UNIQUE,
  setup_hash TEXT UNIQUE,
  setup_expires INTEGER NOT NULL,
  token_hash TEXT UNIQUE,
  disabled INTEGER NOT NULL DEFAULT 0,
  managed INTEGER NOT NULL DEFAULT 0,
  temporary INTEGER NOT NULL DEFAULT 0,
  rotate INTEGER NOT NULL DEFAULT 0,
  asset_key TEXT,
  last_contact INTEGER
);
CREATE TABLE IF NOT EXISTS invite_codes (
  device TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
  code_hash TEXT UNIQUE,
  ticket_hash TEXT UNIQUE,
  CHECK ((code_hash IS NULL) != (ticket_hash IS NULL))
);
CREATE TABLE IF NOT EXISTS requests (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  device TEXT NOT NULL REFERENCES devices(id),
  direction TEXT NOT NULL CHECK(direction IN ('incoming', 'outgoing')),
  note TEXT NOT NULL,
  status TEXT NOT NULL,
  expires INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS grants (
  device TEXT PRIMARY KEY REFERENCES devices(id),
  mode TEXT NOT NULL CHECK(mode IN ('attended', 'timed')),
  expires INTEGER NOT NULL,
  id TEXT,
  started INTEGER NOT NULL DEFAULT 0,
  modern INTEGER NOT NULL DEFAULT 0,
  desktop TEXT NOT NULL DEFAULT 'starting',
  files TEXT NOT NULL DEFAULT 'off',
  files_id TEXT,
  files_until INTEGER NOT NULL DEFAULT 0,
  last_check INTEGER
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
  revoked INTEGER NOT NULL DEFAULT 0,
  grant_id TEXT,
  scope TEXT NOT NULL DEFAULT 'desktop',
  opened INTEGER NOT NULL DEFAULT 0,
  retry_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS opening (
  device TEXT NOT NULL,
  scope TEXT NOT NULL,
  grant_id TEXT NOT NULL,
  nonce TEXT NOT NULL,
  until INTEGER NOT NULL,
  PRIMARY KEY(device, scope)
);
CREATE TABLE IF NOT EXISTS retiring (
  mesh_group TEXT PRIMARY KEY,
  asset_key TEXT NOT NULL,
  retry_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS history (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  device TEXT NOT NULL,
  request_id INTEGER,
  created INTEGER NOT NULL,
  event TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS history_device ON history(device, id);
CREATE INDEX IF NOT EXISTS requests_device ON requests(device, status, expires);
CREATE INDEX IF NOT EXISTS shares_device ON shares(device, revoked, expires);
"""

# Each surface can start first. Hold the write lock throughout schema inspection and
# migration. Keep old grants usable by clients that predate session-specific IDs.
ADDITIONS = {
    "devices": {
        "managed": "INTEGER NOT NULL DEFAULT 0",
        "temporary": "INTEGER NOT NULL DEFAULT 0",
        "rotate": "INTEGER NOT NULL DEFAULT 0",
        "asset_key": "TEXT",
        "last_contact": "INTEGER",
    },
    "grants": {
        "id": "TEXT",
        "modern": "INTEGER NOT NULL DEFAULT 0",
        "desktop": "TEXT NOT NULL DEFAULT 'starting'",
        "files": "TEXT NOT NULL DEFAULT 'off'",
        "files_until": "INTEGER NOT NULL DEFAULT 0",
        "last_check": "INTEGER",
        "files_id": "TEXT",
        "started": "INTEGER NOT NULL DEFAULT 0",
    },
    "shares": {
        "grant_id": "TEXT",
        "scope": "TEXT NOT NULL DEFAULT 'desktop'",
        "retry_at": "INTEGER NOT NULL DEFAULT 0",
        "opened": "INTEGER NOT NULL DEFAULT 0",
    },
}


class Store:
    def __init__(self, path):
        self.path = path
        with self.transaction() as db:
            for statement in SCHEMA.split(";"):
                if statement.strip():
                    db.execute(statement)
            for table, additions in ADDITIONS.items():
                known = {row["name"] for row in db.execute(f"PRAGMA table_info({table})")}
                for column, definition in additions.items():
                    if column not in known:
                        db.execute(f"ALTER TABLE {table} ADD COLUMN {column} {definition}")
            db.execute("UPDATE grants SET id=lower(hex(randomblob(16))) WHERE id IS NULL")
            db.execute("CREATE UNIQUE INDEX IF NOT EXISTS grant_ids ON grants(id)")
            definition = db.execute("SELECT sql FROM sqlite_master WHERE name='requests'").fetchone()[0]
            if "AUTOINCREMENT" not in definition.upper():
                db.execute("ALTER TABLE requests RENAME TO old_requests")
                db.execute(definition.replace("INTEGER PRIMARY KEY", "INTEGER PRIMARY KEY AUTOINCREMENT"))
                db.execute("INSERT INTO requests SELECT * FROM old_requests")
                db.execute("DROP TABLE old_requests")
                db.execute("CREATE INDEX requests_device ON requests(device, status, expires)")
                # Old watchers can remember IDs which are no longer present in this DB.
                db.execute(
                    "UPDATE sqlite_sequence SET seq=max(seq,?) WHERE name='requests'", (int(time.time()),)
                )

    @contextmanager
    def transaction(self, *, write=True):
        db = sqlite3.connect(self.path, timeout=5)
        db.row_factory = sqlite3.Row
        try:
            db.execute("PRAGMA foreign_keys = ON")
            db.execute("BEGIN IMMEDIATE" if write else "BEGIN")
            yield db
            db.commit()
        except BaseException:
            db.rollback()
            raise
        finally:
            db.close()


def record(db, device, event, stamp, request_id=None):
    db.execute(
        "INSERT INTO history(device,request_id,created,event) VALUES (?,?,?,?)",
        (device, request_id, stamp, event),
    )


def revoke(db, device, stamp, reason="ended"):
    changed = db.execute("DELETE FROM grants WHERE device = ?", (device,)).rowcount
    db.execute("UPDATE shares SET revoked = 1 WHERE device = ?", (device,))
    if changed:
        record(db, device, reason, stamp)
        db.execute(
            "UPDATE devices SET disabled=1, token_hash=NULL, setup_hash=NULL WHERE id=? AND temporary=1",
            (device,),
        )
        # Foreground agents can present a fresh identity on their next run.
        # Never unpin a device while its old MeshCentral group still applies.
        db.execute("UPDATE devices SET rotate=1 WHERE id=? AND managed=1 AND temporary=0", (device,))


def stop_files(db, device, stamp, reason="files_ended"):
    db.execute("UPDATE shares SET revoked=1 WHERE device=? AND scope='files'", (device,))
    db.execute("DELETE FROM opening WHERE device=? AND scope='files'", (device,))
    if db.execute(
        "UPDATE grants SET files='off',files_until=0,files_id=NULL WHERE device=? AND files!='off'", (device,)
    ).rowcount:
        record(db, device, reason, stamp)
