import hashlib
import hmac
import secrets
import sqlite3
import threading
import time
from collections import defaultdict, deque
from datetime import UTC, datetime
from pathlib import Path
from urllib.parse import urlsplit

from flask import (
    Flask,
    abort,
    jsonify,
    redirect,
    render_template,
    request,
    send_file,
    session,
)

from .invitations import GROUP, TICKET, artifact, code_hash, issue_code, maintain_groups, personalize
from .mesh import MeshError
from .sessions import SessionProblem, flush_revocations, observe, open_share
from .store import Store, record, revoke, stop_files

PENDING_SECONDS = 30 * 60
MAX_HOURS = 30 * 24
FILES_SECONDS = 30 * 60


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
        lambda stamp: datetime.fromtimestamp(stamp, UTC).strftime("%Y-%m-%d %H:%M UTC"),
        "utc",
    )
    store = Store(settings["database"])
    app.extensions["request_help_store"] = store
    provisioner = settings.get("provisioner")
    app.extensions["request_help_provisioner"] = provisioner
    app.extensions["request_help_mesh"] = mesh
    app.extensions["request_help_clock"] = clock
    viewer = getattr(mesh, "viewer_origin", "") if surface == "private" else ""
    form_targets = "'self'" + (" " + viewer if viewer else "")

    def now():
        return int(clock())

    @app.errorhandler(SessionProblem)
    def session_problem(exc):
        return render_template("problem.html", detail=exc.detail), exc.code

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
        if request.path.startswith("/inbox") and exc.code in (400, 403, 409, 410, 503):
            detail = "Refresh the private inbox and try again." if exc.code == 403 else exc.description
            return render_template("problem.html", detail=detail), exc.code
        return jsonify(error=exc.description), exc.code

    @app.after_request
    def headers(response):
        response.headers.update(
            {
                "Cache-Control": "no-store",
                # no-referrer also suppresses the Origin of HTML form POSTs in Chromium.
                "Referrer-Policy": "same-origin" if surface == "private" else "no-referrer",
                "X-Content-Type-Options": "nosniff",
                "Content-Security-Policy": (
                    f"default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; form-action {form_targets}; "
                    "frame-ancestors 'none'; base-uri 'none'"
                ),
            }
        )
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
        if (
            not auth
            or auth.type != "basic"
            or auth.username != "owner"
            or not equal(
                auth.password or "",
                settings["owner_password"],
            )
        ):
            return (
                jsonify(error="Owner sign-in required"),
                401,
                {"WWW-Authenticate": 'Basic realm="Support inbox", charset="UTF-8"'},
            )
        if mutation and (
            request.headers.get("Origin") != settings["private_origin"]
            or not session.get("csrf")
            or not equal(request.form.get("csrf", ""), session["csrf"])
        ):
            abort(403, "Invalid form origin or token")
        return None

    def flush():
        flush_revocations(store, mesh, now)

    def add_grant(db, device_id, mode, expires, modern, request_id=None):
        identifier = secrets.token_hex(16)
        db.execute(
            "INSERT INTO grants(device,mode,expires,id,modern,started) VALUES (?,?,?,?,?,?)",
            (device_id, mode, expires, identifier, int(modern), now()),
        )
        record(db, device_id, mode + "_started", now(), request_id)
        return {"id": identifier, "mode": mode, "expires": expires, "server_time": now()}

    def create_request(db, device_id, direction, note):
        stamp = now()
        existing = db.execute(
            "SELECT id, expires, direction FROM requests WHERE device=? "
            "AND status IN ('pending','accepted') AND expires>? ORDER BY id DESC LIMIT 1",
            (device_id, stamp),
        ).fetchone()
        if existing:
            if direction != existing["direction"]:
                abort(409, "There is already a request for this computer. Respond to it first.")
            return {"id": existing["id"], "expires": existing["expires"], "duplicate": True}
        expires = stamp + PENDING_SECONDS
        cursor = db.execute(
            "INSERT INTO requests(device,direction,note,status,expires) VALUES (?,?,?,'pending',?)",
            (device_id, direction, note, expires),
        )
        record(db, device_id, direction + "_requested", stamp, cursor.lastrowid)
        if direction == "incoming":
            db.execute("INSERT INTO events(created) VALUES (?)", (stamp,))
        return {"id": cursor.lastrowid, "expires": expires}

    @app.get("/healthz")
    def health():
        # Container liveness alone misses unreadable template and static folders.
        page = "invite" if surface == "public" else "inbox"
        for name in ("base", page):
            app.jinja_env.get_template(name + ".html")
        for name in ("inbox.css", page + ".js"):
            with (Path(app.static_folder) / name).open("rb") as stream:
                if not stream.read(1):
                    abort(503, "Missing application assets.")
        with store.transaction(write=False) as db:
            db.execute("SELECT 1 FROM devices LIMIT 1")
        return jsonify(status="ok")

    if surface == "public":
        attempts = defaultdict(deque)
        attempt_lock = threading.Lock()

        def throttle(*, code=False):
            # This process is reachable only through the narrowly routed tunnel.
            # A global bound also covers missing or untrusted proxy metadata.
            ip = request.headers.get("CF-Connecting-IP", request.remote_addr or "local")[:64]
            stamp = now()
            limits = (("total", 240), ("ip:" + ip, 20))
            if code:
                limits = (("code-total", 60), ("code-ip:" + ip, 5))
            with attempt_lock:
                for key, maximum in limits:
                    history = attempts[key]
                    while history and history[0] <= stamp - 60:
                        history.popleft()
                    if len(history) >= maximum:
                        abort(429, "Please wait a minute and try again.")
                # An already limited source must not exhaust everyone else's budget.
                for key, _ in limits:
                    attempts[key].append(stamp)
                if len(attempts) > 512:
                    for k in list(attempts):
                        if not attempts[k] or attempts[k][-1] <= stamp - 60:
                            del attempts[k]

        def package(name):
            try:
                return artifact(settings.get("release"), name, settings["public_origin"])
            except (OSError, KeyError, TypeError, ValueError):
                abort(503, "This version is unavailable. Ask Dovie to check the download.")

        pending = "setup_hash IS NOT NULL AND setup_expires>:now AND disabled=0 AND managed=1 AND temporary=1"

        def invitation(db, ticket, *, claim=False):
            if not isinstance(ticket, str) or not TICKET.fullmatch(ticket):
                abort(410, "This invitation is invalid. Ask Dovie for a new link.")
            match = "setup_hash=:hash"
            if claim:
                match += " OR id=(SELECT device FROM invite_codes WHERE ticket_hash=:hash)"
            row = db.execute(
                f"SELECT id FROM devices WHERE ({match}) AND {pending}",
                {"hash": digest(ticket), "now": now()},
            ).fetchone()
            if not row:
                abort(410, "This invitation has expired, was cancelled, or has already been used.")
            return row["id"]

        def code_device(db, hashed):
            row = db.execute(
                f"SELECT id FROM devices JOIN invite_codes ON device=id WHERE code_hash=:hash AND {pending}",
                {"hash": hashed, "now": now()},
            ).fetchone()
            if not row:
                abort(410, "Check the code or ask Dovie for a new invitation.")
            return row["id"]

        @app.get("/invite")
        def invite_page():
            return render_template("invite.html")

        @app.post("/api/invite/download")
        def download():
            data = body()
            by_code = "code" in data
            throttle(code=by_code)
            with store.transaction(write=False) as db:
                if set(data) == {"code"}:
                    hashed = code_hash(data["code"])
                    device_id = code_device(db, hashed)
                    ticket = secrets.token_urlsafe(32)
                elif set(data) == {"ticket"}:
                    ticket = data["ticket"]
                    invitation(db, ticket)
                else:
                    abort(400, "Provide either a code or a full invitation.")
            path = package("request-help.exe")
            try:
                binary = personalize(path, ticket)
            except (ValueError, OSError):
                abort(503, "This download is unavailable. Ask Dovie for a new link.")
            if by_code:
                # Exchange the code once, only after the package is ready. Recheck
                # under the write lock in case another download, claim or cancellation won.
                with store.transaction() as db:
                    if code_device(db, hashed) != device_id:
                        abort(410, "Ask Dovie for a new invitation.")
                    db.execute(
                        "UPDATE invite_codes SET code_hash=NULL,ticket_hash=? WHERE device=?",
                        (digest(ticket), device_id),
                    )
            return (
                binary,
                200,
                {
                    "Content-Type": "application/octet-stream",
                    "Content-Disposition": 'attachment; filename="Request-Help.exe"',
                    "X-Content-SHA256": hashlib.sha256(binary).hexdigest(),
                },
            )

        @app.post("/api/device/claim")
        def claim():
            throttle()
            data = body()
            if data.get("attended") is not True:
                abort(400, "Approve attended help on this computer first.")
            token = secrets.token_urlsafe(32)
            with store.transaction() as db:
                device_id = invitation(db, data.get("ticket"), claim=True)
                db.execute("DELETE FROM invite_codes WHERE device=?", (device_id,))
                db.execute(
                    "UPDATE devices SET setup_hash=NULL, token_hash=?,last_contact=? WHERE id=?",
                    (digest(token), now(), device_id),
                )
                grant = add_grant(db, device_id, "attended", now() + PENDING_SECONDS, True)
                db.execute("INSERT INTO events(created) VALUES (?)", (now(),))
            return jsonify(token=token, device=device_id, grant=grant), 201

        @app.get("/api/device/installer")
        def installer():
            with store.transaction(write=False) as db:
                row = device(db)
                if not row["managed"] or not row["temporary"]:
                    abort(403)
                grant = active(db, row["id"], {"grant": request.headers.get("X-Request-Help-Grant")})
                # A newly opened viewer can race the last UI refresh. The
                # optional install must be initiated while support is idle.
                if (
                    grant["desktop"] not in ("starting", "ready", "disconnected")
                    or grant["files"] != "off"
                    or db.execute("SELECT 1 FROM shares WHERE device=?", (row["id"],)).fetchone()
                    or db.execute("SELECT 1 FROM opening WHERE device=?", (row["id"],)).fetchone()
                ):
                    abort(409, "Disconnect the viewer before installing for repeat help.")
            path = package("Request-Help-Windows-x64.exe")
            response = send_file(path, conditional=False, as_attachment=True)
            response.headers["X-Content-SHA256"] = hashlib.sha256(path.read_bytes()).hexdigest()
            return response

        @app.post("/api/device/keep")
        def keep():
            data = body()
            with store.transaction() as db:
                row = device(db)
                if not row["managed"] or data.get("keep") is not True:
                    abort(403)
                active(db, row["id"], data)
                if not row["temporary"]:
                    return "", 204
                db.execute("UPDATE devices SET temporary=0 WHERE id=?", (row["id"],))
                record(db, row["id"], "installed", now())
            return "", 204

        def active(db, device_id, data):
            grant = db.execute(
                "SELECT * FROM grants WHERE device=? AND expires>?", (device_id, now())
            ).fetchone()
            if not grant or grant["id"] != data.get("grant"):
                abort(409, "This session has ended.")
            return grant

        @app.post("/api/device/files")
        def files():
            data = body()
            action = data.get("action")
            with store.transaction() as db:
                device_id = device(db)["id"]
                grant = active(db, device_id, data)
                if not grant["files_id"] or data.get("prompt") != grant["files_id"]:
                    abort(409, "That file request is no longer current.")
                if action == "approve":
                    if grant["files"] != "requested" or grant["files_until"] <= now():
                        abort(409, "This file request has expired.")
                    db.execute(
                        "UPDATE grants SET files='approved',files_until=? WHERE id=?",
                        (min(now() + FILES_SECONDS, grant["expires"]), grant["id"]),
                    )
                    record(db, device_id, "files_approved", now())
                elif action in ("decline", "stop"):
                    stop_files(
                        db, device_id, now(), "files_declined" if action == "decline" else "files_ended"
                    )
                else:
                    abort(400, "Choose a file access action.")
            return "", 204

        @app.post("/api/device/enroll")
        def enroll():
            throttle()
            setup = body().get("setup")
            if not isinstance(setup, str) or len(setup) != 43:
                abort(401)
            token = secrets.token_urlsafe(32)
            with store.transaction() as db:
                row = db.execute(
                    "SELECT id FROM devices WHERE setup_hash=? AND setup_expires>? AND disabled=0 AND managed=0",
                    (digest(setup), now()),
                ).fetchone()
                if not row:
                    abort(401, "Setup profile was already used or has expired")
                db.execute(
                    "UPDATE devices SET setup_hash=NULL, token_hash=? WHERE id=?", (digest(token), row["id"])
                )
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
                grant = db.execute(
                    "SELECT id,mode,expires,desktop,files,files_id,files_until,last_check FROM grants "
                    "WHERE device=? AND expires>?",
                    (row["id"], now()),
                ).fetchone()
                db.execute(
                    "UPDATE devices SET last_contact=? WHERE id=? AND "
                    "(last_contact IS NULL OR last_contact<?)",
                    (now(), row["id"], now() - 10),
                )
                recent = db.execute(
                    "SELECT id,status,expires FROM requests WHERE device=? ORDER BY id DESC LIMIT 1",
                    (row["id"],),
                ).fetchone()
                current = dict(grant) if grant else None
                if current:
                    current["managed"] = bool(row["managed"])
                    if (current["last_check"] or 0) < now() - 20 and current["desktop"] != "starting":
                        current["desktop"] = "checking"
                    if current["files_until"] <= now():
                        current["files"] = "off"
                return jsonify(
                    requests=[dict(item) for item in pending],
                    grant=current,
                    server_time=now(),
                    recent=dict(recent) if recent else None,
                    temporary=bool(row["temporary"]),
                    preparing=bool(row["rotate"]),
                )

        @app.post("/api/device/request")
        def ask():
            data = body()
            if "cancel" in data:
                selected = data["cancel"]
                if type(selected) is not int or not 0 < selected < 2**63:
                    abort(400, "Select a support request.")
                with store.transaction() as db:
                    device_id = device(db)["id"]
                    if not db.execute(
                        "UPDATE requests SET status='cancelled' WHERE device=? AND id=? "
                        "AND direction='incoming' AND status IN ('pending','accepted') AND expires>?",
                        (device_id, selected, now()),
                    ).rowcount:
                        abort(409, "The request is no longer waiting.")
                    record(db, device_id, "cancelled", now(), selected)
                return "", 204
            note = data.get("note")
            if not isinstance(note, str) or not 1 <= len(note.strip()) <= 400:
                abort(400, "Describe the issue in 1 to 400 characters")
            with store.transaction() as db:
                row = device(db)
                if (
                    row["temporary"]
                    or db.execute(
                        "SELECT 1 FROM grants WHERE device=? AND expires>?", (row["id"], now())
                    ).fetchone()
                ):
                    abort(409, "End the current session before requesting more help.")
                return jsonify(create_request(db, row["id"], "incoming", note.strip())), 201

        @app.post("/api/device/grant")
        def grant_access():
            data = body()
            mode = data.get("mode")
            with store.transaction() as db:
                row = device(db)
                if row["temporary"]:
                    abort(403, "Install Request Help to allow repeat access.")
                if row["managed"] and data.get("protocol") != 2:
                    abort(400, "Update Request Help before starting another session.")
                if row["managed"] and (
                    row["rotate"]
                    or db.execute("SELECT 1 FROM grants WHERE device=?", (row["id"],)).fetchone()
                ):
                    abort(409, "Wait for the previous session to finish before trying again.")
                device_id = row["id"]
                if mode == "timed":
                    hours = data.get("hours")
                    if type(hours) is not int or not 1 <= hours <= MAX_HOURS:
                        abort(400, "Choose a whole number of hours between 1 and 720")
                    expires = now() + hours * 3600
                elif mode == "attended":
                    id_ = data.get("request")
                    if type(id_) is not int or not 0 < id_ < 2**63:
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
                active = db.execute(
                    "SELECT 1 FROM grants WHERE device=? AND expires>?", (device_id, now())
                ).fetchone()
                if active:
                    abort(409, "End the current access window first")
                revoke(db, device_id, now(), "expired")
                grant = add_grant(
                    db,
                    device_id,
                    mode,
                    expires,
                    data.get("protocol") == 2,
                    id_ if mode == "attended" else None,
                )
            return jsonify(grant), 201

        @app.post("/api/device/end")
        def end():
            data = body()
            with store.transaction() as db:
                device_id = device(db)["id"]
                grant = db.execute("SELECT * FROM grants WHERE device=?", (device_id,)).fetchone()
                if grant and (grant["modern"] or "grant" in data) and data.get("grant") != grant["id"]:
                    abort(409, "This access window has already ended.")
                revoke(db, device_id, now())
                if data.get("unpair") is True:
                    db.execute(
                        "UPDATE devices SET disabled=1,token_hash=NULL,setup_hash=NULL WHERE id=?",
                        (device_id,),
                    )
                    db.execute(
                        "UPDATE requests SET status='cancelled' WHERE device=? "
                        "AND status IN ('pending','accepted')",
                        (device_id,),
                    )
                    record(db, device_id, "unpaired", now())
            return "", 204

        @app.get("/api/device/agent/<platform>/<asset>")
        def agent_asset(platform, asset):
            if platform not in {"windows-x86_64", "macos-x86_64", "macos-aarch64", "linux-x86_64"}:
                abort(404)
            if asset not in {"manifest.json", "meshagent", "meshagent.exe", "meshagent.msh"}:
                abort(404)
            with store.transaction() as db:
                row = device(db)
                grant = db.execute(
                    "SELECT id FROM grants WHERE device=? AND expires>?", (row["id"], now())
                ).fetchone()
                if not grant:
                    abort(403, "Remote help is off")
                if row["managed"] and request.headers.get("X-Request-Help-Grant") != grant["id"]:
                    abort(409, "This session has ended.")
                root = settings.get("agent_assets")
                if not root:
                    abort(503, "Agent downloads have not been configured")
                path = Path(root) / (row["asset_key"] or row["id"]) / platform / asset
                if not path.is_file():
                    abort(404, "No verified agent for this platform")
            return send_file(path, conditional=False)

        @app.post("/api/device/decline")
        def decline():
            id_ = body().get("request")
            if type(id_) is not int or not 0 < id_ < 2**63:
                abort(400, "Select a support request")
            with store.transaction() as db:
                device_id = device(db)["id"]
                if not db.execute(
                    "UPDATE requests SET status='declined' WHERE id=? AND device=? "
                    "AND direction='outgoing' AND status='pending' AND expires>?",
                    (id_, device_id, now()),
                ).rowcount:
                    abort(409, "The request is no longer pending.")
                record(db, device_id, "declined", now(), id_)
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
            rows = db.execute(
                "SELECT id FROM events WHERE id>? AND created>=? ORDER BY id LIMIT 100",
                (after, now() - 7 * 86400),
            ).fetchall()
        return jsonify(
            events=[{"id": row["id"], "type": "support.requested", "inbox_path": "/inbox"} for row in rows],
            next_cursor=rows[-1]["id"] if rows else after,
        )

    @app.get("/")
    @app.get("/inbox")
    def inbox():
        if failure := owner():
            return failure
        session.setdefault("csrf", secrets.token_urlsafe(32))
        with store.transaction() as db:
            devices = db.execute(
                "SELECT devices.*, grants.mode, grants.expires, grants.desktop, grants.files, "
                "grants.files_until, grants.last_check FROM devices "
                "LEFT JOIN grants ON grants.device=devices.id AND grants.expires>? "
                "WHERE disabled=0 ORDER BY label",
                (now(),),
            ).fetchall()
            requests = db.execute(
                "SELECT requests.*, devices.label FROM requests JOIN devices ON devices.id=device "
                "WHERE expires>? AND status IN ('pending','accepted') AND devices.disabled=0 "
                "ORDER BY requests.id DESC",
                (now(),),
            ).fetchall()
            activity = db.execute(
                "SELECT history.*,devices.label FROM history "
                "LEFT JOIN devices ON history.device=devices.id "
                "ORDER BY history.id DESC LIMIT 20"
            ).fetchall()
        return render_template(
            "inbox.html",
            devices=devices,
            requests=requests,
            csrf=session["csrf"],
            can_invite=provisioner is not None,
            now=now(),
            activity=activity,
        )

    @app.post("/inbox/invitations")
    def invite():
        if failure := owner(True):
            return failure
        label = request.form.get("label", "").strip()
        if not 1 <= len(label) <= 80:
            abort(400, "Name this computer in 1 to 80 characters.")
        if not provisioner:
            abort(503, "Invitation downloads are not configured.")
        ticket = secrets.token_urlsafe(32)
        device_id = secrets.token_hex(16)
        try:
            group = provisioner.create(device_id)
        except (MeshError, OSError, KeyError, TypeError, ValueError):
            abort(503, "Could not prepare the Windows app. Check the release and MeshCentral connection.")
        expires = now() + PENDING_SECONDS
        try:
            with store.transaction() as db:
                db.execute(
                    "INSERT INTO devices(id,label,mesh_group,setup_hash,setup_expires,managed,temporary) "
                    "VALUES (?,?,?,?,?,1,1)",
                    (device_id, label, group, digest(ticket), expires),
                )
                code = issue_code(db, device_id)
                record(db, device_id, "invited", now())
        except BaseException:
            provisioner.remove(device_id, group)
            raise
        return render_template(
            "link.html",
            label=label,
            expires=expires,
            device_id=device_id,
            csrf=session["csrf"],
            address=settings["public_origin"] + "/invite",
            ticket=ticket,
            code=code,
        ), 201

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
                db.execute(
                    "INSERT INTO devices(id,label,mesh_group,setup_hash,setup_expires) VALUES (?,?,?,?,?)",
                    (device_id, label, group, digest(setup), now() + 86400),
                )
        except sqlite3.IntegrityError:
            abort(409, "That MeshCentral group already belongs to a device")
        return (
            jsonify(api=settings["public_origin"], setup=setup, device=device_id),
            201,
            {"Content-Disposition": 'attachment; filename="device.request-help-profile"'},
        )

    @app.post("/inbox/requests/<int:id_>/<action>")
    def request_action(id_, action):
        if failure := owner(True):
            return failure
        if action not in ("accept", "decline", "cancel") or not 0 < id_ < 2**63:
            abort(404)
        with store.transaction() as db:
            item = db.execute(
                "SELECT device,direction,status FROM requests WHERE id=? AND expires>?", (id_, now())
            ).fetchone()
            transitions = {
                ("incoming", "pending", "accept"): "accepted",
                ("incoming", "pending", "decline"): "declined",
                ("incoming", "accepted", "cancel"): "cancelled",
                ("outgoing", "pending", "cancel"): "cancelled",
            }
            status = item and transitions.get((item["direction"], item["status"], action))
            if not status:
                abort(409, "The request was already handled or expired")
            db.execute("UPDATE requests SET status=? WHERE id=?", (status, id_))
            record(db, item["device"], status, now(), id_)
        return redirect("/inbox", 303)

    @app.post("/inbox/devices/<device_id>/<action>")
    def device_action(device_id, action):
        if failure := owner(True):
            return failure
        if action in ("open", "open-files"):
            scope = "files" if action == "open-files" else "desktop"
            return redirect(open_share(store, mesh, device_id, scope, now), 303)
        with store.transaction() as db:
            row = db.execute("SELECT * FROM devices WHERE id=? AND disabled=0", (device_id,)).fetchone()
            if row is None:
                abort(404)
            grant = db.execute(
                "SELECT * FROM grants WHERE device=? AND expires>?", (device_id, now())
            ).fetchone()
            if action == "request":
                if not row["token_hash"] or row["temporary"] or grant:
                    abort(409, "Request a new connection from an idle, installed computer.")
                create_request(db, device_id, "outgoing", "")
            elif action in ("revoke", "disable"):
                revoke(db, device_id, now(), "revoked")
                db.execute(
                    "UPDATE requests SET status='cancelled' WHERE device=? "
                    "AND status IN ('pending','accepted')",
                    (device_id,),
                )
                if action == "disable":
                    db.execute("DELETE FROM invite_codes WHERE device=?", (device_id,))
                    db.execute(
                        "UPDATE devices SET disabled=1, token_hash=NULL, setup_hash=NULL WHERE id=?",
                        (device_id,),
                    )
                    record(db, device_id, "disabled", now())
            elif action in ("request-files", "stop-files", "disconnect"):
                if not grant:
                    abort(409, "Remote help has ended.")
                if action == "request-files":
                    if not row["managed"] or not grant["modern"]:
                        abort(409, "Use the updated invitation app for separate file access.")
                    if grant["files"] != "off":
                        abort(409, "File access is already requested or approved.")
                    # Desktop control is paused while both file prompts are answered.
                    # A stale approval cannot be applied to a later request.
                    db.execute("UPDATE shares SET revoked=1 WHERE device=? AND scope='desktop'", (device_id,))
                    db.execute("DELETE FROM opening WHERE device=? AND scope='desktop'", (device_id,))
                    db.execute(
                        "UPDATE grants SET desktop='disconnected',files='pausing',files_id=?,"
                        "files_until=? WHERE id=?",
                        (secrets.token_hex(16), min(now() + 180, grant["expires"]), grant["id"]),
                    )
                    record(db, device_id, "files_requested", now())
                elif action == "stop-files":
                    stop_files(db, device_id, now())
                else:
                    db.execute("UPDATE shares SET revoked=1 WHERE device=? AND scope='desktop'", (device_id,))
                    db.execute("DELETE FROM opening WHERE device=? AND scope='desktop'", (device_id,))
                    db.execute("UPDATE grants SET desktop='disconnected' WHERE device=?", (device_id,))
                    record(db, device_id, "desktop_disconnected", now())
            else:
                abort(404)
        if action in ("revoke", "disable", "request-files", "stop-files", "disconnect"):
            flush()
        return redirect("/inbox", 303)

    app.extensions["flush_revocations"] = flush
    return app


def maintenance(app):
    store = app.extensions["request_help_store"]
    clock = app.extensions["request_help_clock"]
    stamp = int(clock())
    with store.transaction() as db:
        for row in db.execute("SELECT device FROM grants WHERE expires<=?", (stamp,)).fetchall():
            revoke(db, row["device"], stamp, "expired")
        for row in db.execute(
            "SELECT device FROM grants WHERE files!='off' AND files_until<=?", (stamp,)
        ).fetchall():
            stop_files(db, row["device"], stamp, "files_expired")
        db.execute("DELETE FROM requests WHERE expires < ?", (stamp - 86400,))
        db.execute("DELETE FROM events WHERE created < ?", (stamp - 7 * 86400,))
        db.execute("DELETE FROM history WHERE created < ?", (stamp - 7 * 86400,))
        db.execute("DELETE FROM shares WHERE expires<=?", (stamp,))
        db.execute("DELETE FROM opening WHERE until<=?", (stamp,))
        db.execute(
            "UPDATE devices SET disabled=1,setup_hash=NULL WHERE managed=1 AND temporary=1 "
            "AND setup_hash IS NOT NULL AND setup_expires<=?",
            (stamp,),
        )
    app.extensions["flush_revocations"]()
    observe(store, app.extensions["request_help_mesh"], lambda: int(clock()))
    provisioner = app.extensions["request_help_provisioner"]
    if provisioner:
        maintain_groups(store, provisioner, stamp)
