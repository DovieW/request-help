from datetime import datetime, timezone
import hashlib
import hmac
from pathlib import Path
import re
import secrets
import sqlite3
import time
from urllib.parse import urlsplit

from flask import Flask, abort, jsonify, redirect, render_template, request, send_file, session

from .mesh import MeshError
from .store import Store, revoke

PENDING_SECONDS = 30 * 60
MAX_HOURS = 30 * 24
GROUP = re.compile(r"mesh//[a-zA-Z0-9@$_-]{32,128}\Z")


def digest(secret):
    return hashlib.sha256(secret.encode()).hexdigest()


def equal(left, right):
    return hmac.compare_digest(digest(left), digest(right))


def make_app(surface, settings, mesh=None, clock=time.time):
    app = Flask(__name__)
    app.config.update(
        MAX_CONTENT_LENGTH=8192,
        SESSION_COOKIE_NAME="__Host-request-help",
        SESSION_COOKIE_SECURE=True,
        SESSION_COOKIE_HTTPONLY=True,
        SESSION_COOKIE_SAMESITE="Strict",
        SECRET_KEY=settings.get("session_key"),
        TRUSTED_HOSTS=[urlsplit(settings[surface + "_origin"]).hostname],
    )
    app.add_template_filter(
        lambda stamp: datetime.fromtimestamp(stamp, timezone.utc).strftime("%Y-%m-%d %H:%M UTC"),
        "utc",
    )
    store = Store(settings["database"])
    app.extensions["request_help_store"] = store

    def now():
        return int(clock())

    @app.errorhandler(400)
    @app.errorhandler(401)
    @app.errorhandler(403)
    @app.errorhandler(404)
    @app.errorhandler(409)
    @app.errorhandler(410)
    @app.errorhandler(413)
    @app.errorhandler(429)
    @app.errorhandler(503)
    def error(exc):
        return jsonify(error=exc.description), exc.code

    @app.after_request
    def headers(response):
        response.headers.update({
            "Cache-Control": "no-store",
            "Referrer-Policy": "no-referrer",
            "X-Content-Type-Options": "nosniff",
            "Content-Security-Policy": (
                "default-src 'none'; style-src 'self'; form-action 'self'; "
                "frame-ancestors 'none'; base-uri 'none'"
            ),
        })
        return response

    def body():
        data = request.get_json(silent=True)
        if not isinstance(data, dict):
            abort(400, "Expected a JSON object")
        return data

    def bearer():
        raw = request.headers.get("Authorization", "")
        return raw[7:] if raw.startswith("Bearer ") else ""

    def device(db):
        token = bearer()
        if not token:
            abort(401)
        row = db.execute(
            "SELECT * FROM devices WHERE token_hash = ? AND disabled = 0",
            (digest(token),),
        ).fetchone()
        if row is None:
            abort(401)
        return row

    def owner(mutation=False):
        auth = request.authorization
        if not auth or auth.type != "basic" or auth.username != "owner" or not equal(
            auth.password or "", settings["owner_password"],
        ):
            return jsonify(error="Owner sign-in required"), 401, {
                "WWW-Authenticate": 'Basic realm="Support inbox", charset="UTF-8"'
            }
        if mutation and (
            request.headers.get("Origin") != settings["private_origin"]
            or not session.get("csrf")
            or not equal(request.form.get("csrf", ""), session["csrf"])
        ):
            abort(403, "Invalid form origin or token")
        return None

    def flush_revocations():
        if mesh is None:
            return
        with store.transaction() as db:
            for share in db.execute(
                "SELECT * FROM shares WHERE revoked = 1 AND expires > ? LIMIT 8",
                (now(),),
            ).fetchall():
                try:
                    mesh.remove(share["node"], share["id"])
                except MeshError:
                    break
                db.execute("DELETE FROM shares WHERE id = ?", (share["id"],))

    def create_request(db, device_id, direction, note):
        stamp = now()
        existing = db.execute(
            "SELECT id, expires FROM requests WHERE device=? AND direction=? "
            "AND status='pending' AND expires>?",
            (device_id, direction, stamp),
        ).fetchone()
        if existing:
            return dict(existing)
        expires = stamp + PENDING_SECONDS
        cursor = db.execute(
            "INSERT INTO requests(device,direction,note,status,expires) VALUES (?,?,?,'pending',?)",
            (device_id, direction, note, expires),
        )
        if direction == "incoming":
            db.execute("INSERT INTO events(created) VALUES (?)", (stamp,))
        return {"id": cursor.lastrowid, "expires": expires}

    @app.get("/healthz")
    def health():
        return jsonify(status="ok")

    if surface == "public":
        @app.post("/api/device/enroll")
        def enroll():
            setup = body().get("setup")
            if not isinstance(setup, str) or len(setup) != 43:
                abort(401)
            token = secrets.token_urlsafe(32)
            with store.transaction() as db:
                row = db.execute(
                    "SELECT id FROM devices WHERE setup_hash=? AND setup_expires>? AND disabled=0",
                    (digest(setup), now()),
                ).fetchone()
                if not row:
                    abort(401, "Setup profile was already used or has expired")
                db.execute("UPDATE devices SET setup_hash=NULL, token_hash=? WHERE id=?",
                           (digest(token), row["id"]))
            return jsonify(device=row["id"], token=token)

        @app.get("/api/device/state")
        def state():
            with store.transaction() as db:
                row = device(db)
                pending = db.execute(
                    "SELECT id,direction,status,expires FROM requests WHERE device=? "
                    "AND status IN ('pending','accepted') AND expires>? ORDER BY id DESC LIMIT 10",
                    (row["id"], now()),
                )
                grant = db.execute("SELECT mode,expires FROM grants WHERE device=? AND expires>?",
                                   (row["id"], now())).fetchone()
                return jsonify(requests=[dict(item) for item in pending],
                               grant=dict(grant) if grant else None, server_time=now())

        @app.post("/api/device/request")
        def ask():
            note = body().get("note")
            if not isinstance(note, str) or not 1 <= len(note.strip()) <= 400:
                abort(400, "Describe the issue in 1 to 400 characters")
            with store.transaction() as db:
                return jsonify(create_request(db, device(db)["id"], "incoming", note.strip())), 201

        @app.post("/api/device/grant")
        def grant_access():
            data = body()
            mode = data.get("mode")
            with store.transaction() as db:
                device_id = device(db)["id"]
                if mode == "timed":
                    hours = data.get("hours")
                    if type(hours) is not int or not 1 <= hours <= MAX_HOURS:
                        abort(400, "Choose a whole number of hours between 1 and 720")
                    expires = now() + hours * 3600
                elif mode == "attended":
                    id_ = data.get("request")
                    if type(id_) is not int:
                        abort(400, "Select a support request")
                    selected = db.execute(
                        "SELECT id FROM requests WHERE id=? AND device=? AND expires>? AND "
                        "((direction='incoming' AND status='accepted') OR "
                        "(direction='outgoing' AND status='pending'))",
                        (id_, device_id, now()),
                    ).fetchone()
                    if not selected:
                        abort(409, "The request is unavailable")
                    db.execute("UPDATE requests SET status='used' WHERE id=?", (id_,))
                    expires = now() + PENDING_SECONDS
                else:
                    abort(400, "Choose an access mode")
                active = db.execute("SELECT 1 FROM grants WHERE device=? AND expires>?",
                                    (device_id, now())).fetchone()
                if active:
                    abort(409, "End the current access window first")
                revoke(db, device_id)
                db.execute("INSERT INTO grants VALUES (?,?,?)", (device_id, mode, expires))
            return jsonify(mode=mode, expires=expires, server_time=now()), 201

        @app.post("/api/device/end")
        def end():
            with store.transaction() as db:
                revoke(db, device(db)["id"])
            return "", 204

        @app.get("/api/device/agent/<platform>/<asset>")
        def agent_asset(platform, asset):
            if platform not in {"windows-x86_64", "macos-x86_64", "macos-aarch64", "linux-x86_64"}:
                abort(404)
            if asset not in {"manifest.json", "meshagent", "meshagent.exe", "meshagent.msh"}:
                abort(404)
            with store.transaction() as db:
                row = device(db)
                grant = db.execute("SELECT 1 FROM grants WHERE device=? AND expires>?",
                                   (row["id"], now())).fetchone()
                if not grant:
                    abort(403, "Remote help is off")
                root = settings.get("agent_assets")
                if not root:
                    abort(503, "Agent downloads have not been configured")
                path = Path(root) / row["id"] / platform / asset
                if not path.is_file():
                    abort(404, "No verified agent for this platform")
            return send_file(path, conditional=False)

        @app.post("/api/device/decline")
        def decline():
            id_ = body().get("request")
            if type(id_) is not int:
                abort(400, "Select a support request")
            with store.transaction() as db:
                device_id = device(db)["id"]
                db.execute("UPDATE requests SET status='declined' WHERE id=? AND device=? "
                           "AND direction='outgoing' AND status='pending'", (id_, device_id))
            return "", 204
        return app

    @app.get("/api/notifications")
    def notifications():
        if not bearer() or not equal(bearer(), settings["feed_token"]):
            abort(401)
        try:
            after = int(request.args.get("after", 0))
            if not 0 <= after < 2**63:
                raise ValueError
        except ValueError:
            abort(400, "Invalid cursor")
        with store.transaction() as db:
            rows = db.execute("SELECT id FROM events WHERE id>? AND created>=? ORDER BY id LIMIT 100",
                              (after, now() - 7 * 86400)).fetchall()
        return jsonify(events=[{"id": row["id"], "type": "support.requested",
                                "inbox_path": "/inbox"} for row in rows],
                       next_cursor=rows[-1]["id"] if rows else after)

    @app.get("/")
    @app.get("/inbox")
    def inbox():
        if failure := owner():
            return failure
        session.setdefault("csrf", secrets.token_urlsafe(32))
        with store.transaction() as db:
            devices = db.execute(
                "SELECT devices.*, grants.mode, grants.expires FROM devices "
                "LEFT JOIN grants ON grants.device=devices.id AND grants.expires>? "
                "WHERE disabled=0 ORDER BY label", (now(),),
            ).fetchall()
            requests = db.execute(
                "SELECT requests.*, devices.label FROM requests JOIN devices ON devices.id=device "
                "WHERE expires>? AND status IN ('pending','accepted') AND devices.disabled=0 "
                "ORDER BY requests.id DESC", (now(),),
            ).fetchall()
        return render_template("inbox.html", devices=devices, requests=requests, csrf=session["csrf"])

    @app.post("/inbox/profiles")
    def profile():
        if failure := owner(True):
            return failure
        label = request.form.get("label", "").strip()
        group = request.form.get("group", "").strip()
        if not 1 <= len(label) <= 80 or not GROUP.fullmatch(group):
            abort(400, "Enter a device name and a dedicated MeshCentral group ID")
        setup = secrets.token_urlsafe(32)
        device_id = secrets.token_hex(16)
        try:
            with store.transaction() as db:
                db.execute("INSERT INTO devices(id,label,mesh_group,setup_hash,setup_expires) "
                           "VALUES (?,?,?,?,?)", (device_id, label, group,
                                                 digest(setup), now() + 86400))
        except sqlite3.IntegrityError:
            abort(409, "That MeshCentral group already belongs to a device")
        return jsonify(api=settings["public_origin"], setup=setup, device=device_id), 201, {
            "Content-Disposition": 'attachment; filename="device.request-help-profile"'
        }

    @app.post("/inbox/requests/<int:id_>/<action>")
    def request_action(id_, action):
        if failure := owner(True):
            return failure
        status = {"accept": "accepted", "decline": "declined"}.get(action)
        if status is None:
            abort(404)
        with store.transaction() as db:
            changed = db.execute("UPDATE requests SET status=? WHERE id=? AND expires>? "
                                 "AND direction='incoming' AND status='pending'",
                                 (status, id_, now())).rowcount
            if not changed:
                abort(409, "The request was already handled or expired")
        return redirect("/inbox", 303)

    @app.post("/inbox/devices/<device_id>/<action>")
    def device_action(device_id, action):
        if failure := owner(True):
            return failure
        with store.transaction() as db:
            row = db.execute("SELECT * FROM devices WHERE id=? AND disabled=0",
                             (device_id,)).fetchone()
            if row is None:
                abort(404)
            if action == "request":
                if not row["token_hash"]:
                    abort(409, "The device has not registered yet")
                create_request(db, device_id, "outgoing", "")
            elif action in ("revoke", "disable"):
                revoke(db, device_id)
                db.execute("UPDATE requests SET status='cancelled' WHERE device=? "
                           "AND status IN ('pending','accepted')", (device_id,))
                if action == "disable":
                    db.execute("UPDATE devices SET disabled=1, token_hash=NULL, setup_hash=NULL "
                               "WHERE id=?", (device_id,))
            elif action == "open":
                active = db.execute("SELECT * FROM grants WHERE device=? AND expires>?",
                                    (device_id, now())).fetchone()
                if not active or mesh is None:
                    abort(409, "Remote help has not started")
                if db.execute("SELECT 1 FROM shares WHERE device=? AND revoked=1 AND expires>?",
                              (device_id, now())).fetchone():
                    abort(409, "Wait for the previous session to disconnect")
                try:
                    node = mesh.online_node(row["mesh_group"], row["mesh_node"])
                    if not node:
                        abort(409, "Waiting for the registered agent")
                    public_id, url = mesh.create(node, active["expires"], active["mode"] == "attended")
                except MeshError:
                    abort(503, "The private MeshCentral service is unavailable")
                db.execute("UPDATE devices SET mesh_node=? WHERE id=?", (node, device_id))
                db.execute("INSERT INTO shares(id,device,node,expires) VALUES (?,?,?,?)",
                           (public_id, device_id, node, active["expires"]))
                return redirect(url, 303)
            else:
                abort(404)
        if action in ("revoke", "disable"):
            flush_revocations()
        return redirect("/inbox", 303)

    app.extensions["flush_revocations"] = flush_revocations
    return app


def maintenance(app):
    store = app.extensions["request_help_store"]
    stamp = int(time.time())
    with store.transaction() as db:
        db.execute("DELETE FROM requests WHERE expires < ?", (stamp - 86400,))
        db.execute("DELETE FROM events WHERE created < ?", (stamp - 7 * 86400,))
        db.execute("DELETE FROM grants WHERE expires <= ?", (stamp,))
        db.execute("DELETE FROM shares WHERE expires <= ?", (stamp,))
    app.extensions["flush_revocations"]()
