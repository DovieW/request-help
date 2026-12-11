import base64
from pathlib import Path
import tempfile
import unittest

from request_help.app import make_app


class MeshDouble:
    removed = None
    other_node = False

    def online_node(self, group, pinned):
        node = "node//other" if self.other_node else "node//matched"
        return None if pinned and pinned != node else node

    def create(self, node, expires, attended):
        self.last_share = (node, expires, attended)
        return "share-1", "https://viewer.example.test/sharing?c=fake"

    def remove(self, node, share):
        self.removed = (node, share)


class Flow(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.now = 10000
        self.mesh = MeshDouble()
        self.settings = dict(database=Path(self.directory.name) / "test.sqlite",
                             owner_password="example owner", session_key="example session",
                             feed_token="example feed", public_origin="https://public.example.test",
                             private_origin="https://private.example.test")
        self.private = make_app("private", self.settings, self.mesh, lambda: self.now).test_client()
        self.public = make_app("public", self.settings, clock=lambda: self.now).test_client()
        self.private_url = self.settings["private_origin"]
        self.public_url = self.settings["public_origin"]
        self.owner_headers = {"Authorization": "Basic " + base64.b64encode(
            b"owner:example owner").decode(), "Origin": self.private_url}
        self.private.get("/inbox", base_url=self.private_url, headers=self.owner_headers)
        with self.private.session_transaction(base_url=self.private_url) as session:
            self.csrf = session["csrf"]

    def owner_post(self, path, **data):
        return self.private.post(path, base_url=self.private_url, headers=self.owner_headers,
                                 data=dict(data, csrf=self.csrf))

    def public_post(self, path, **data):
        return self.public.post("/api/device/" + path, base_url=self.public_url,
                                headers=getattr(self, "device_headers", {}), json=data)

    def profile(self):
        result = self.owner_post("/inbox/profiles", label="Family computer",
                                 group="mesh//" + "A" * 64)
        self.assertEqual(result.status_code, 201)
        return result.json["setup"]

    def enroll(self):
        setup = self.profile()
        response = self.public_post("enroll", setup=setup)
        self.assertEqual(response.status_code, 200)
        self.device_id = response.json["device"]
        self.device_headers = {"Authorization": "Bearer " + response.json["token"]}
        self.assertEqual(self.public_post("enroll", setup=setup).status_code, 401)

    def device_action(self, action):
        return self.owner_post(f"/inbox/devices/{self.device_id}/{action}")

    def test_boundary_and_private_feed(self):
        self.assertEqual(self.public.get("/inbox", base_url=self.public_url).status_code, 404)
        self.assertEqual(self.public.get("/api/notifications", base_url=self.public_url).status_code, 404)
        feed = {"Authorization": "Bearer example feed"}
        self.assertEqual(self.private.get("/inbox", base_url=self.private_url, headers=feed).status_code, 401)
        self.enroll()
        self.public_post("request", note="private note")
        self.public_post("request", note="duplicate note")
        response = self.private.get("/api/notifications", base_url=self.private_url, headers=feed)
        self.assertEqual(response.json, {
            "events": [{"id": 1, "type": "support.requested", "inbox_path": "/inbox"}],
            "next_cursor": 1,
        })
        self.assertEqual(self.private.post("/inbox/profiles", base_url=self.private_url,
                                           headers=self.owner_headers).status_code, 403)

    def test_expired_profile(self):
        setup = self.profile()
        self.now += 86400
        self.assertEqual(self.public_post("enroll", setup=setup).status_code, 401)

    def test_attended_grant_and_disconnect(self):
        self.enroll()
        id_ = self.public_post("request", note="Printer problem").json["id"]
        self.assertEqual(self.device_action("open").status_code, 409)
        self.assertEqual(self.public_post("grant", mode="attended", request=id_).status_code, 409)
        self.assertEqual(self.owner_post(f"/inbox/requests/{id_}/accept").status_code, 303)
        self.assertEqual(self.public_post("grant", mode="attended", request=id_).status_code, 201)
        self.assertEqual(self.device_action("open").status_code, 303)
        self.assertEqual(self.mesh.last_share, ("node//matched", self.now + 1800, True))
        self.assertEqual(self.device_action("revoke").status_code, 303)
        self.assertEqual(self.mesh.removed, ("node//matched", "share-1"))
        self.assertEqual(self.device_action("open").status_code, 409)
        self.assertEqual(self.public_post("grant", mode="attended", request=id_).status_code, 409)

    def test_timed_grant_and_expiry(self):
        self.enroll()
        self.assertEqual(self.public_post("grant", mode="timed", hours=721).status_code, 400)
        self.assertEqual(self.public_post("grant", mode="timed", hours=720).status_code, 201)
        self.assertEqual(self.device_action("open").status_code, 303)
        self.assertEqual(self.mesh.last_share, ("node//matched", self.now + 30 * 86400, False))
        self.now += 30 * 86400
        self.assertEqual(self.device_action("open").status_code, 409)
        self.assertEqual(self.public_post("grant", mode="timed", hours=1).status_code, 201)
        self.mesh.other_node = True
        self.assertEqual(self.device_action("open").status_code, 409)


if __name__ == "__main__":
    unittest.main()
