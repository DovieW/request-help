"""Desktop and file sharing. MeshCentral calls never hold a SQLite transaction."""

import secrets

from .mesh import Mesh, MeshError, MissingNode
from .store import record, stop_files

OPEN_TIMEOUT = 120


class SessionProblem(Exception):
    def __init__(self, detail, code=409):
        self.detail = detail
        self.code = code


def _permitted(grant, scope, stamp):
    return (
        grant
        and grant["expires"] > stamp
        and (
            (scope == "desktop" and grant["files"] in ("off", "connected"))
            or (scope == "files" and grant["files"] == "approved" and grant["files_until"] > stamp)
        )
    )


def open_share(store, mesh, device_id, scope, now):
    if mesh is None:
        raise SessionProblem("The support server is unavailable.", 503)
    nonce = secrets.token_hex(16)
    with store.transaction() as db:
        device = db.execute("SELECT * FROM devices WHERE id=? AND disabled=0", (device_id,)).fetchone()
        if device is None:
            raise SessionProblem("This computer has been removed.", 404)
        grant = db.execute("SELECT * FROM grants WHERE device=?", (device_id,)).fetchone()
        stamp = now()
        if not _permitted(grant, scope, stamp):
            raise SessionProblem("Wait for the person to approve access on their computer.")
        if db.execute(
            "SELECT 1 FROM shares WHERE device=? AND expires>? AND (revoked=1 OR scope=?)",
            (device_id, stamp, scope),
        ).fetchone():
            raise SessionProblem("A viewer is already open or disconnecting. Close it before reconnecting.")
        db.execute("DELETE FROM opening WHERE until<=?", (stamp,))
        if not db.execute(
            "INSERT OR IGNORE INTO opening VALUES (?,?,?,?,?)",
            (device_id, scope, grant["id"], nonce, stamp + 45),
        ).rowcount:
            raise SessionProblem("The viewer is already opening.")

    try:
        node = mesh.online_node(device["mesh_group"], device["mesh_node"])
        if not node:
            raise SessionProblem("Waiting for the registered agent. Check the app and try again.")
        expires = grant["expires"] if scope == "desktop" else min(grant["expires"], grant["files_until"])
        if expires <= now():
            raise SessionProblem("The access window has expired.")
        if scope == "files":
            share, url = mesh.create_files(node, expires)
        else:
            share, url = mesh.create(node, expires, grant["mode"] == "attended")
        try:
            with store.transaction() as db:
                current = db.execute(
                    "SELECT * FROM grants WHERE device=? AND id=?", (device_id, grant["id"])
                ).fetchone()
                still_opening = db.execute(
                    "SELECT 1 FROM opening WHERE nonce=? AND until>?", (nonce, now())
                ).fetchone()
                if not still_opening or not _permitted(current, scope, now()):
                    raise SessionProblem("Access ended while the viewer was opening.")
                if not db.execute(
                    "UPDATE devices SET mesh_node=? WHERE id=? AND disabled=0 "
                    "AND (mesh_node IS NULL OR mesh_node=?)",
                    (node, device_id, node),
                ).rowcount:
                    raise SessionProblem("The device identity changed. Pair it again before connecting.")
                db.execute(
                    "INSERT INTO shares(id,device,node,expires,grant_id,scope,opened) VALUES (?,?,?,?,?,?,?)",
                    (share, device_id, node, expires, grant["id"], scope, now()),
                )
                if scope == "files":
                    db.execute("UPDATE grants SET files='opening' WHERE id=?", (grant["id"],))
                else:
                    db.execute("UPDATE grants SET desktop='opening' WHERE id=?", (grant["id"],))
                record(db, device_id, scope + "_opening", now())
        except BaseException:
            # A stop or an expiry won the race with MeshCentral. Never redirect to
            # the new share. Keep a pending removal if MeshCentral is offline.
            try:
                mesh.remove(node, share)
            except MeshError:
                with store.transaction() as db:
                    db.execute(
                        "INSERT OR IGNORE INTO shares(id,device,node,expires,grant_id,scope,revoked)"
                        " VALUES (?,?,?,?,?,?,1)",
                        (share, device_id, node, expires, grant["id"], scope),
                    )
            raise
        return url
    except MeshError:
        raise SessionProblem(
            "MeshCentral is unavailable. Check the private connection and retry.", 503
        ) from None
    finally:
        with store.transaction() as db:
            db.execute("DELETE FROM opening WHERE nonce=?", (nonce,))


def flush_revocations(store, mesh, now):
    if mesh is None:
        return
    with store.transaction() as db:
        pending = db.execute(
            "SELECT * FROM shares WHERE revoked=1 AND expires>? AND retry_at<=? "
            "ORDER BY retry_at,expires LIMIT 8",
            (now(), now()),
        ).fetchall()
        db.executemany("UPDATE shares SET retry_at=? WHERE id=?", [(now() + 12, s["id"]) for s in pending])
    for share in pending:
        try:
            mesh.remove(share["node"], share["id"])
        except MissingNode:
            # A foreground agent may have already disconnected and been
            # removed. Only retire that node's share with a finished managed
            # group. The next session gets a new group and agent identity.
            with store.transaction(write=False) as db:
                device = db.execute(
                    "SELECT mesh_group FROM devices WHERE id=? AND mesh_node=? AND managed=1 "
                    "AND (disabled=1 OR rotate=1) AND NOT EXISTS(SELECT 1 FROM grants WHERE device=devices.id)",
                    (share["device"], share["node"]),
                ).fetchone()
            if not device:
                continue
            try:
                nodes = mesh.command("nodes").get("nodes")
            except MeshError:
                continue
            if not isinstance(nodes, dict) or nodes.get(device["mesh_group"]):
                continue
        except MeshError:
            continue
        with store.transaction() as db:
            db.execute("DELETE FROM shares WHERE id=? AND revoked=1", (share["id"],))


def observe(store, mesh, now):
    """An approved grant, a live agent and a connected viewer are distinct."""
    if mesh is None:
        return
    with store.transaction(write=False) as db:
        observed = db.execute(
            "SELECT g.id,d.mesh_group,d.mesh_node FROM grants g JOIN devices d "
            "ON d.id=g.device WHERE g.expires>? AND d.disabled=0",
            (now(),),
        ).fetchall()
    if not observed:
        return
    try:
        nodes = mesh.command("nodes").get("nodes", {})
    except MeshError:
        # The last observation will become stale. Do not infer a disconnect.
        return
    with store.transaction() as db:
        stamp = now()
        for row in observed:
            grant = db.execute("SELECT * FROM grants WHERE id=? AND expires>?", (row["id"], stamp)).fetchone()
            if not grant:
                continue
            device = grant["device"]
            group = nodes.get(row["mesh_group"], [])
            node = Mesh.match_node(group, row["mesh_node"])
            sessions = (group[0].get("sessions") or {}) if node else {}
            scopes = dict(
                db.execute(
                    "SELECT scope,opened FROM shares WHERE grant_id=? AND revoked=0 AND expires>?",
                    (grant["id"], stamp),
                )
            )
            desktop = grant["desktop"]
            if not node:
                starting = desktop == "starting" and not group and stamp - grant["started"] < 45
                desktop = "starting" if starting else "offline"
                if group and (
                    len(group) != 1 or (row["mesh_node"] and group[0].get("_id") != row["mesh_node"])
                ):
                    desktop = "mismatch"
                if "desktop" in scopes:
                    db.execute(
                        "UPDATE shares SET revoked=1 WHERE grant_id=? AND scope='desktop'", (grant["id"],)
                    )
            elif "desktop" in scopes and sessions.get("kvm"):
                desktop = "connected"
            elif desktop == "connected" or (
                "desktop" in scopes and scopes["desktop"] + OPEN_TIMEOUT <= stamp
            ):
                desktop = "disconnected"
                db.execute("UPDATE shares SET revoked=1 WHERE grant_id=? AND scope='desktop'", (grant["id"],))
            elif "desktop" in scopes:
                desktop = "opening"
            elif desktop != "disconnected":
                desktop = "ready"
            if desktop != grant["desktop"]:
                record(db, device, "desktop_" + desktop, stamp)
            db.execute("UPDATE grants SET desktop=?,last_check=? WHERE id=?", (desktop, stamp, grant["id"]))
            if (
                grant["files"] == "pausing"
                and node
                and not sessions.get("kvm")
                and not db.execute(
                    "SELECT 1 FROM shares WHERE device=? AND scope='desktop'", (device,)
                ).fetchone()
            ):
                db.execute("UPDATE grants SET files='requested' WHERE id=?", (grant["id"],))
            if "files" in scopes and sessions.get("files") and grant["files"] == "opening":
                db.execute("UPDATE grants SET files='connected' WHERE id=?", (grant["id"],))
                record(db, device, "files_connected", stamp)
            elif grant["files"] == "connected" and not sessions.get("files"):
                stop_files(db, device, stamp)
            elif "files" in scopes and (
                not node or (grant["files"] == "opening" and scopes["files"] + OPEN_TIMEOUT <= stamp)
            ):
                stop_files(db, device, stamp, "files_unavailable")
