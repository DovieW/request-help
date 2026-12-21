"""End-to-end HTTP flows using fake MeshCentral and deliberately inert files."""

import base64
import hashlib
import json
import re
import sqlite3
import tempfile
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

from request_help.app import maintenance, make_app
from request_help.invitations import BRIDGE_RIGHTS, MAGIC, Provisioner, personalize
from request_help.mesh import Mesh, MeshError, MissingNode
from request_help.sessions import SessionProblem, open_share
from request_help.store import Store


class Broker:
    def __init__(self):
        self.groups = {}
        self.generated = 0
        self.created = []
        self.removed = []
        self.fail_remove = False
        self.calls = []

    def command(self, action, **kwargs):
        self.calls.append((action, kwargs))
        if action == "createmesh":
            self.generated += 1
            key = "mesh//" + base64.b64encode(bytes([self.generated]) * 48).decode()
            self.groups[key] = [{"_id": "node//demo", "conn": 1, "sessions": {}}]
            return {"meshid": key}
        if action == "addmeshuser":
            assert kwargs["meshadmin"] == BRIDGE_RIGHTS
        if action == "deletemesh":
            self.groups.pop(kwargs["meshid"])
        if action == "nodes":
            return {"nodes": self.groups}
        return {"result": "ok"}

    def online_node(self, group, pinned):
        return Mesh.match_node(self.groups[group], pinned)

    def create(self, node, expires, attended):
        self.created.append(("desktop", node, expires, attended))
        return f"desktop{len(self.created)}", "https://viewer.example.test/sharing?c=desktop"

    def create_files(self, node, expires):
        self.created.append(("files", node, expires, True))
        return f"files{len(self.created)}", "https://viewer.example.test/sharing?c=files"

    def remove(self, node, share):
        if self.fail_remove:
            raise MeshError("temporarily offline")
        self.removed.append(share)


class Invitations(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.now = 1_800_000_000
        self.mesh = Broker()
        self.mesh.viewer_origin = "https://viewer.example.test"
        self.private_url = "https://owner.example.test"
        self.public_url = "https://support.example.test"
        self.assets = self.root / "agents"
        self.assets.mkdir()
        self.release = self.root / "release"
        self.release.mkdir()
        files = {}
        for name in ("request-help.exe", "meshagent.exe", "Request-Help-Windows-x64.exe"):
            content = b"MZ-inert-fixture-" + name.encode()
            (self.release / name).write_bytes(content)
            files[name] = hashlib.sha256(content).hexdigest()
        (self.release / "release.json").write_text(json.dumps({"origin": self.public_url, "files": files}))
        provisioner = Provisioner(self.mesh, "bridge", self.public_url, self.assets, self.release, "0" * 96)
        config = {
            "database": self.root / "db",
            "public_origin": self.public_url,
            "private_origin": self.private_url,
            "agent_assets": self.assets,
            "release": self.release,
            "owner_password": "test",
            "feed_token": "feed",
            "session_key": "fixture",
            "provisioner": provisioner,
        }
        self.app = make_app("private", config, self.mesh, lambda: self.now)
        self.store = self.app.extensions["request_help_store"]
        self.public = make_app("public", config, clock=lambda: self.now).test_client()
        self.owner = self.app.test_client()
        self.headers = {
            "Origin": self.private_url,
            "Authorization": "Basic " + base64.b64encode(b"owner:test").decode(),
        }
        self.owner.get("/inbox", base_url=self.private_url, headers=self.headers)
        with self.owner.session_transaction(base_url=self.private_url) as session:
            self.csrf = session["csrf"]
        self.auth = {}

    def post(self, path, **data):
        return self.owner.post(
            "/inbox/" + path,
            base_url=self.private_url,
            headers=self.headers,
            data={"csrf": self.csrf, **data},
        )

    def api(self, route, **payload):
        return self.public.post(
            "/api/device/" + route, base_url=self.public_url, headers=self.auth, json=payload
        )

    def state(self):
        return self.public.get("/api/device/state", base_url=self.public_url, headers=self.auth).json

    def invite(self):
        reply = self.post("invitations", label="Aunt's Windows PC")
        self.assertEqual(reply.status_code, 201)
        self.ticket = re.search(rb"/invite#([a-zA-Z0-9_-]{43})", reply.data).group(1).decode()
        self.code = re.search(rb'id="code"[^>]+value="([A-Z2-9]{4}-[A-Z2-9]{4})"', reply.data)[1].decode()
        self.assertIn(b"support.example.test/invite</strong>", reply.data)
        with self.store.transaction() as db:
            self.device = db.execute("SELECT id FROM devices ORDER BY rowid DESC").fetchone()[0]
        self.action = lambda verb: self.post("devices/" + self.device + "/" + verb)
        self.group = next(reversed(self.mesh.groups))

    def claim(self, keep=False):
        self.invite()
        response = self.api("claim", ticket=self.ticket, attended=True)
        self.assertEqual(response.status_code, 201)
        self.auth = {"Authorization": "Bearer " + response.json["token"]}
        self.grant = response.json["grant"]["id"]
        if keep:
            self.assertEqual(self.api("keep", keep=True, grant=self.grant).status_code, 204)

    def download(self):
        return self.public.post(
            "/api/invite/download", base_url=self.public_url, json={"ticket": self.ticket}
        )

    def enter_code(self, code, ip="127.0.0.1"):
        return self.public.application.test_client().post(
            "/api/invite/download",
            base_url=self.public_url,
            headers={"CF-Connecting-IP": ip},
            json={"code": code},
        )

    def code_ticket(self):
        response = self.enter_code(self.code.lower().replace("-", " "))
        self.assertEqual(response.status_code, 200)
        self.assertEqual(response.headers["Cache-Control"], "no-store")
        self.assertEqual(hashlib.sha256(response.data).hexdigest(), response.headers["X-Content-SHA256"])
        ticket = response.data.removesuffix(MAGIC)[:-32][-43:].decode()
        self.assertNotEqual(ticket, self.ticket)
        self.assertEqual(response.data, personalize(self.release / "request-help.exe", ticket))
        return ticket

    def test_code_and_link_share_one_attended_claim(self):
        self.invite()
        page = self.public.get("/invite", base_url=self.public_url)
        self.assertIn(b'for="code"', page.data)
        inbox = self.owner.get("/inbox", base_url=self.private_url, headers=self.headers)
        for secret in (self.ticket, self.code, self.code.replace("-", "")):
            self.assertNotIn(secret.encode(), page.data + inbox.data + self.store.path.read_bytes())
        ticket = self.code_ticket()
        self.assertNotIn(ticket.encode(), self.store.path.read_bytes())
        self.assertEqual(self.enter_code(self.code).status_code, 410)
        self.assertEqual(self.download().status_code, 200)
        self.assertEqual(self.action("open").status_code, 409)
        self.assertEqual(self.api("claim", ticket=self.code, attended=True).status_code, 410)
        self.assertEqual(self.api("claim", ticket=ticket, attended=False).status_code, 400)
        self.assertEqual(self.api("enroll", setup=ticket).status_code, 401)
        response = self.api("claim", ticket=ticket, attended=True)
        self.assertEqual(response.status_code, 201)
        self.assertEqual(response.json["device"], self.device)
        self.assertEqual(response.json["grant"]["mode"], "attended")
        self.assertEqual(self.download().status_code, 410)
        self.assertEqual(self.api("claim", ticket=self.ticket, attended=True).status_code, 410)
        self.assertEqual(self.api("claim", ticket=ticket, attended=True).status_code, 410)
        with self.store.transaction() as db:
            self.assertFalse(db.execute("SELECT 1 FROM invite_codes").fetchone())
            self.assertEqual(db.execute("SELECT files FROM grants").fetchone()[0], "off")

    def test_link_claim_also_retires_code_and_downloaded_copy(self):
        self.invite()
        self.assertEqual(self.api("claim", ticket=self.ticket, attended=True).status_code, 201)
        self.assertEqual(self.enter_code(self.code).status_code, 410)
        self.invite()
        ticket = self.code_ticket()
        self.assertEqual(self.api("claim", ticket=self.ticket, attended=True).status_code, 201)
        self.assertEqual(self.api("claim", ticket=ticket, attended=True).status_code, 410)

    def test_code_and_download_expire_or_cancel_together(self):
        for cancel in (True, False):
            self.invite()
            self.now += 1799
            ticket = self.code_ticket()
            if cancel:
                self.assertEqual(self.action("disable").status_code, 303)
            else:
                self.now += 1
            self.assertEqual(self.api("claim", ticket=ticket, attended=True).status_code, 410)
            self.assertEqual(self.download().status_code, 410)
            self.invite()
            if cancel:
                self.action("disable")
            else:
                self.now += 1800
            self.assertEqual(self.enter_code(self.code).status_code, 410)
        maintenance(self.app)
        with self.store.transaction() as db:
            self.assertFalse(db.execute("SELECT 1 FROM invite_codes").fetchone())

    def test_code_collisions_retry_without_changing_first_invitation(self):
        with patch("request_help.invitations.secrets.choice", side_effect="A" * 16 + "B" * 8):
            self.invite()
            first = self.code
            self.invite()
        self.assertEqual(first, "AAAA-AAAA")
        self.assertEqual(self.code, "BBBB-BBBB")
        self.assertEqual(self.enter_code(first).status_code, 200)
        self.assertEqual(self.enter_code(self.code).status_code, 200)

    def test_failed_package_does_not_spend_code(self):
        self.invite()
        path = self.release / "request-help.exe"
        original = path.read_bytes()
        path.write_bytes(b"MZchanged")
        self.assertEqual(self.enter_code(self.code).status_code, 503)
        path.write_bytes(original)
        self.code_ticket()

    def test_code_rechecks_after_build_and_allows_only_one_exchange(self):
        self.invite()
        ready = threading.Barrier(2, timeout=5)

        def build(path, ticket):
            ready.wait()
            return personalize(path, ticket)

        with patch("request_help.app.personalize", build), ThreadPoolExecutor(2) as pool:
            responses = list(pool.map(self.enter_code, [self.code, self.code]))
        self.assertEqual(sorted(r.status_code for r in responses), [200, 410])
        self.invite()

        def cancel(path, ticket):
            self.action("disable")
            return personalize(path, ticket)

        with patch("request_help.app.personalize", cancel):
            self.assertEqual(self.enter_code(self.code).status_code, 410)

    def test_invalid_codes_are_uniform_and_throttled_separately(self):
        self.invite()
        mixed = self.public.post(
            "/api/invite/download", base_url=self.public_url, json={"code": self.code, "ticket": self.ticket}
        )
        self.assertEqual(mixed.status_code, 400)
        wrong = ("A" if self.code[0] != "A" else "B") + self.code[1:]
        for bad in (wrong, [], None, "ABC", "ß234567"):
            result = self.enter_code(bad, "192.0.2.1")
            self.assertEqual(result.status_code, 410)
            self.assertEqual(result.json, {"error": "Check the code or ask Dovie for a new invitation."})
        self.assertEqual(self.enter_code(self.code, "192.0.2.1").status_code, 429)
        for index in range(54):
            self.assertEqual(self.enter_code(wrong, f"198.51.100.{index}").status_code, 410)
        self.assertEqual(self.enter_code(self.code).status_code, 429)
        self.assertEqual(self.download().status_code, 200)
        self.now += 60
        self.assertEqual(self.enter_code(self.code, "192.0.2.1").status_code, 200)

    def test_preexisting_link_survives_code_table_migration(self):
        self.invite()
        with self.store.transaction() as db:
            db.execute("DROP TABLE invite_codes")
        Store(self.store.path)
        self.assertEqual(self.download().status_code, 200)
        self.assertEqual(self.api("claim", ticket=self.ticket, attended=True).status_code, 201)

    def test_download_is_inert_until_explicit_consent(self):
        self.invite()
        self.assertEqual(self.public.get("/invite", base_url=self.public_url).status_code, 200)
        a = self.download()
        self.assertEqual(a.status_code, 200)
        self.assertEqual(a.data, self.download().data)
        self.assertEqual(a.headers["Cache-Control"], "no-store")
        self.assertEqual(hashlib.sha256(a.data).hexdigest(), a.headers["X-Content-SHA256"])
        self.assertTrue(a.data.endswith(MAGIC))
        self.assertNotIn(self.group.encode(), a.data)
        self.assertEqual(self.api("claim", ticket=self.ticket).status_code, 400)
        self.assertEqual(self.api("enroll", setup=self.ticket).status_code, 401)
        self.assertEqual(self.action("open").status_code, 409)
        self.assertEqual(self.api("claim", ticket=self.ticket, attended=True).status_code, 201)
        self.assertEqual(self.api("claim", ticket=self.ticket, attended=True).status_code, 410)
        self.assertEqual(self.download().status_code, 410)
        self.assertEqual(self.mesh.created, [])

    def test_expiry_removes_group_and_assets(self):
        self.invite()
        self.assertTrue((self.assets / self.device / "windows-x86_64/manifest.json").exists())
        self.now += 1800
        self.assertEqual(self.download().status_code, 410)
        maintenance(self.app)
        self.assertFalse((self.assets / self.device).exists())
        self.assertEqual(len(self.mesh.groups), 0)

    def test_tampered_asset_not_served(self):
        self.invite()
        (self.release / "request-help.exe").write_bytes(b"MZchanged")
        self.assertEqual(self.download().status_code, 503)

    def test_requires_session_specific_end_and_disallows_unattended_portable(self):
        self.claim()
        self.assertEqual(self.api("grant", mode="timed", hours=1).status_code, 403)
        self.assertEqual(self.api("end").status_code, 409)
        self.assertEqual(self.api("end", grant=self.grant).status_code, 204)
        self.assertEqual(self.api("grant", mode="timed", hours=1).status_code, 401)
        maintenance(self.app)
        self.assertFalse(self.mesh.groups)

    def test_installer_is_only_offered_while_idle(self):
        self.claim()

        def installer():
            with self.public.get(
                "/api/device/installer",
                base_url=self.public_url,
                headers={**self.auth, "X-Request-Help-Grant": self.grant},
            ) as response:
                return response.status_code

        self.assertEqual(installer(), 200)
        self.assertEqual(self.action("open").status_code, 303)
        self.assertEqual(installer(), 409)
        self.action("disconnect")
        self.assertEqual(installer(), 200)
        self.action("request-files")
        self.assertEqual(installer(), 409)

    def test_old_supervisor_cannot_end_successor(self):
        self.claim(keep=True)
        self.action("open")
        self.assertEqual(self.api("end", grant=self.grant).status_code, 204)
        self.assertTrue(self.state()["preparing"])
        self.assertEqual(self.api("grant", mode="timed", hours=1, protocol=2).status_code, 409)
        maintenance(self.app)
        self.assertFalse(self.state()["preparing"])
        self.assertNotIn(self.group, self.mesh.groups)
        self.assertFalse((self.assets / self.device).exists())
        self.assertEqual(len(self.mesh.groups), 1)
        next(iter(self.mesh.groups.values()))[0]["_id"] = "node//next"
        new = self.api("grant", mode="timed", hours=1, protocol=2).json["id"]
        self.assertEqual(self.action("open").status_code, 303)
        with self.public.get(
            "/api/device/agent/windows-x86_64/meshagent.msh",
            base_url=self.public_url,
            headers={**self.auth, "X-Request-Help-Grant": new},
        ) as file:
            self.assertEqual(file.status_code, 200)
            self.assertIn(b"MeshID=0x" + b"02" * 48, file.data)
        self.assertNotEqual(new, self.grant)
        self.assertEqual(self.api("end", grant=self.grant).status_code, 409)
        self.assertEqual(self.state()["grant"]["id"], new)

    def test_old_grant_cannot_download_next_agent_or_installer(self):
        self.claim(keep=True)
        self.api("end", grant=self.grant)
        maintenance(self.app)
        self.assertEqual(self.api("grant", mode="timed", hours=1).status_code, 400)
        self.assertEqual(self.api("grant", mode="timed", hours=1, protocol=2).status_code, 201)
        for route, code in [("agent/windows-x86_64/manifest.json", 409), ("installer", 403)]:
            with self.public.get(
                "/api/device/" + route,
                base_url=self.public_url,
                headers={**self.auth, "X-Request-Help-Grant": self.grant},
            ) as file:
                self.assertEqual(file.status_code, code)

    def test_uninstall_unpairs_and_retires_idle_enrollment(self):
        self.claim(keep=True)
        self.assertEqual(self.api("end", unpair=True, grant="stale").status_code, 409)
        self.assertEqual(self.api("end", grant=self.grant).status_code, 204)
        maintenance(self.app)
        self.assertEqual(self.action("request").status_code, 303)
        self.assertEqual(self.api("end", unpair=True).status_code, 204)
        maintenance(self.app)
        self.assertEqual(
            self.public.get("/api/device/state", base_url=self.public_url, headers=self.auth).status_code, 401
        )
        self.assertFalse(self.mesh.groups)

    def test_request_cursors_survive_cleanup_and_decline_is_visible(self):
        self.claim(keep=True)
        self.api("end", grant=self.grant)
        self.action("request")
        first = self.state()["requests"][0]["id"]
        self.api("decline", request=first)
        self.now += 90000
        maintenance(self.app)
        self.action("request")
        second = self.state()["requests"][0]["id"]
        self.assertGreater(second, first)
        self.api("decline", request=second)
        result = self.api("request", note="screen looks odd")
        self.assertTrue(self.api("request", note="same request").json["duplicate"])
        self.post("requests/" + str(result.json["id"]) + "/decline")
        self.assertEqual(self.state()["recent"]["status"], "declined")

    def test_stages_and_duplicate_open(self):
        self.claim()
        self.assertEqual(self.state()["grant"]["desktop"], "starting")
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["desktop"], "ready")
        self.assertEqual(self.action("open").status_code, 303)
        self.assertEqual(self.action("open").status_code, 409)
        self.assertEqual(len(self.mesh.created), 1)
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["desktop"], "opening")
        self.mesh.groups[self.group][0]["sessions"]["kvm"] = {"user": 1}
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["desktop"], "connected")
        self.mesh.groups[self.group][0]["sessions"].clear()
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["desktop"], "disconnected")
        maintenance(self.app)
        self.assertIn("desktop1", self.mesh.removed)

    def test_cancellation_tracks_the_selected_request_in_both_directions(self):
        self.claim(keep=True)
        self.api("end", grant=self.grant)
        maintenance(self.app)
        self.assertEqual(self.action("request").status_code, 303)
        outgoing = self.state()["requests"][0]["id"]
        self.assertEqual(self.api("request", cancel=outgoing).status_code, 409)
        self.assertEqual(self.api("request", note="another issue").status_code, 409)
        inbox = self.owner.get("/inbox", base_url=self.private_url, headers=self.headers)
        self.assertIn(b"Cancel request", inbox.data)
        self.assertNotIn(b"Request a connection", inbox.data)
        self.assertEqual(self.post(f"requests/{outgoing}/cancel").status_code, 303)
        self.assertEqual(self.state()["recent"]["status"], "cancelled")
        self.assertEqual(self.api("grant", mode="attended", request=outgoing, protocol=2).status_code, 409)
        first = self.api("request", note="printer").json["id"]
        self.assertEqual(self.action("request").status_code, 409)
        self.assertEqual(self.api("request", cancel=True).status_code, 400)
        self.assertEqual(self.api("request", cancel=first).status_code, 204)
        self.assertEqual(self.post(f"requests/{first}/accept").status_code, 409)
        second = self.api("request", note="display").json["id"]
        self.assertEqual(self.post(f"requests/{second}/accept").status_code, 303)
        self.assertEqual(self.api("request", cancel=first).status_code, 409)
        self.assertEqual(self.api("request", note="new note").json["id"], second)
        self.assertEqual(self.api("request", cancel=second).status_code, 204)
        self.assertEqual(self.state()["requests"], [])
        third = self.api("request", note="test").json["id"]
        self.post(f"requests/{third}/accept")
        self.assertEqual(self.post(f"requests/{third}/cancel").status_code, 303)
        self.assertEqual(self.state()["requests"], [])
        self.assertEqual(self.api("grant", mode="attended", request=third, protocol=2).status_code, 409)

    def test_different_devices_cannot_cancel_each_others_notes(self):
        self.claim(keep=True)
        self.api("end", grant=self.grant)
        maintenance(self.app)
        first = self.api("request", note="private request").json["id"]
        self.claim(keep=True)
        self.assertEqual(self.api("request", cancel=first).status_code, 409)
        self.assertEqual(self.post(f"requests/{first}/accept").status_code, 303)

    def test_abandoned_viewers_are_revoked_before_a_retry(self):
        self.claim()
        self.assertEqual(self.action("open").status_code, 303)
        self.now += 121
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["desktop"], "disconnected")
        maintenance(self.app)
        self.assertIn("desktop1", self.mesh.removed)
        self.assertEqual(self.action("request-files").status_code, 303)
        maintenance(self.app)
        prompt = self.state()["grant"]["files_id"]
        self.assertEqual(
            self.api("files", action="approve", grant=self.grant, prompt=prompt).status_code, 204
        )
        self.assertEqual(self.action("open-files").status_code, 303)
        self.now += 121
        maintenance(self.app)
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["files"], "off")
        self.assertIn("files2", self.mesh.removed)
        self.assertEqual(self.action("open-files").status_code, 409)

    def test_unconfirmed_agent_is_reported_offline(self):
        self.claim()
        self.mesh.groups[self.group] = []
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["desktop"], "starting")
        self.now += 45
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["desktop"], "offline")
        self.assertEqual(self.action("open").status_code, 409)

    def test_browser_origin_required_and_viewer_keeps_inbox_open(self):
        self.claim()
        self.mesh.viewer_origin = "https://viewer.example.test"
        maintenance(self.app)
        page = self.owner.get("/inbox", base_url=self.private_url, headers=self.headers)
        self.assertEqual(page.headers["Referrer-Policy"], "same-origin")
        self.assertIn(
            "form-action 'self' https://viewer.example.test;", page.headers["Content-Security-Policy"]
        )
        self.assertIn(b'target="_blank" rel="noopener"', page.data)
        response = self.owner.post(
            "/inbox/invitations",
            base_url=self.private_url,
            headers={**self.headers, "Origin": "null"},
            data={"csrf": self.csrf, "label": "other"},
        )
        self.assertEqual(response.status_code, 403)
        public = self.public.get("/invite", base_url=self.public_url)
        self.assertEqual(public.headers["Referrer-Policy"], "no-referrer")
        self.assertNotIn(self.private_url, public.headers["Content-Security-Policy"])

    def test_file_access_is_separate_even_for_timed_desktop(self):
        self.claim(keep=True)
        self.api("end", grant=self.grant)
        maintenance(self.app)
        self.grant = self.api("grant", mode="timed", hours=1, protocol=2).json["id"]
        self.assertEqual(self.action("open").status_code, 303)
        self.assertEqual(self.action("open-files").status_code, 409)
        self.assertEqual(self.api("files", action="approve", grant=self.grant).status_code, 409)
        self.action("request-files")
        node = next(iter(self.mesh.groups.values()))[0]
        node["sessions"]["kvm"] = {"user": 1}
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["files"], "pausing")
        self.assertEqual(self.mesh.removed, ["desktop1"])
        node["sessions"].clear()
        maintenance(self.app)
        self.assertEqual(self.action("open").status_code, 409)
        first = self.state()["grant"]["files_id"]
        self.assertEqual(self.state()["grant"]["files"], "requested")
        self.api("files", action="decline", grant=self.grant, prompt=first)
        self.assertEqual(self.action("open-files").status_code, 409)
        self.action("request-files")
        maintenance(self.app)
        second = self.state()["grant"]["files_id"]
        self.assertNotEqual(first, second)
        self.assertEqual(self.api("files", action="approve", grant=self.grant, prompt=first).status_code, 409)
        self.api("files", action="approve", grant=self.grant, prompt=second)
        self.assertEqual(self.action("open-files").status_code, 303)
        self.assertEqual(self.mesh.created[-1], ("files", "node//demo", self.now + 1800, True))
        self.assertEqual(self.action("open").status_code, 409)
        node["sessions"]["files"] = {"user": 1}
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["files"], "connected")
        self.assertEqual(self.action("open").status_code, 303)
        self.api("files", action="stop", grant=self.grant, prompt=second)
        maintenance(self.app)
        self.assertEqual(self.mesh.removed, ["desktop1", "files2"])
        self.assertEqual(self.state()["grant"]["files"], "off")
        self.assertEqual(self.action("revoke").status_code, 303)
        self.assertIn("desktop3", self.mesh.removed)

    def test_file_request_expires_without_approval(self):
        self.claim()
        self.action("request-files")
        self.now += 181
        self.assertEqual(self.api("files", action="approve", grant=self.grant).status_code, 409)
        maintenance(self.app)
        self.assertEqual(self.state()["grant"]["files"], "off")

    def test_already_removed_temporary_node_can_retire_only_after_end(self):
        self.claim(keep=True)
        self.action("open")

        def gone(*_):
            raise MissingNode("Node removed")

        self.mesh.remove = gone
        self.action("revoke")
        self.assertTrue(self.state()["preparing"])
        self.mesh.groups[self.group] = []
        self.now += 13
        maintenance(self.app)
        self.assertNotIn(self.group, self.mesh.groups)
        self.assertFalse(self.state()["preparing"])

    def test_request_history_has_ids_without_request_text(self):
        self.claim(keep=True)
        self.api("end", grant=self.grant)
        maintenance(self.app)
        result = self.api("request", note="private sample text")
        request_id = result.json["id"]
        self.post(f"requests/{request_id}/accept")
        reply = self.api("grant", mode="attended", request=request_id, protocol=2)
        self.assertEqual(reply.status_code, 201)
        with self.store.transaction(write=False) as db:
            events = [
                dict(row)
                for row in db.execute("SELECT * FROM history WHERE request_id=? ORDER BY id", (request_id,))
            ]
        self.assertEqual(
            [row["event"] for row in events], ["incoming_requested", "accepted", "attended_started"]
        )
        self.assertNotIn("private sample text", repr(events))

    def test_delayed_remote_revoke_is_retried(self):
        self.claim()
        self.action("open")
        self.mesh.fail_remove = True
        self.action("revoke")
        self.assertFalse(self.mesh.removed)
        self.now += 15
        self.mesh.fail_remove = False
        maintenance(self.app)
        self.assertEqual(self.mesh.removed, ["desktop1"])

    def test_revoke_during_mesh_rpc_does_not_block_or_leave_share(self):
        self.claim()
        wait, finish = threading.Event(), threading.Event()
        errors = []
        create = self.mesh.create

        def blocking(*args):
            wait.set()
            self.assertTrue(finish.wait(timeout=3))
            return create(*args)

        def opening():
            try:
                open_share(self.store, self.mesh, self.device, "desktop", lambda: self.now)
            except SessionProblem as err:
                errors.append(err.code)

        self.mesh.create = blocking
        worker = threading.Thread(target=opening)
        worker.start()
        self.assertTrue(wait.wait(timeout=3))
        try:
            self.assertEqual(self.action("revoke").status_code, 303)
        finally:
            finish.set()
            worker.join(timeout=5)
        self.assertEqual(errors, [409])
        self.assertEqual(self.mesh.removed, ["desktop1"])

    def test_legacy_database_upgrade(self):
        other = self.root / "old.sqlite"
        with closing(sqlite3.connect(other)) as db:
            db.executescript("""
                CREATE TABLE requests(id INTEGER PRIMARY KEY,device TEXT,direction TEXT,
                    note TEXT,status TEXT,expires INTEGER);
                CREATE TABLE grants(device TEXT PRIMARY KEY,mode TEXT,expires INTEGER);
                INSERT INTO grants VALUES ('saved-device','attended',1234567);
                INSERT INTO requests VALUES (9,'saved-device','incoming','test','pending',1234567);
            """)
        Store(other)
        with Store(other).transaction() as db:
            self.assertEqual(db.execute("SELECT length(id) FROM grants").fetchone()[0], 32)
            self.assertEqual(db.execute("SELECT note FROM requests WHERE id=9").fetchone()[0], "test")
            db.execute("DELETE FROM requests")
            self.assertGreater(db.execute("INSERT INTO requests(device) VALUES ('x')").lastrowid, 9)
