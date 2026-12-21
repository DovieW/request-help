"""Release gates and TLS health checks run without making network connections."""

import hashlib
import logging
import os
import struct
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from request_help.invitations import MAGIC, artifact
from request_help.mesh import Mesh, MeshError, MissingNode
from request_help.readiness import check, refresh
from tools.stage_release import stage


class ReadinessTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.origin = "https://support.example.test"

    def test_checked_release_and_tamper_detection(self):
        def pe(name, content):
            binary = bytearray(160)
            binary[:2] = b"MZ"
            struct.pack_into("<I", binary, 60, 80)
            struct.pack_into("<4sH", binary, 80, b"PE\0\0", 0x8664)
            path = self.root / name
            path.write_bytes(binary + content)
            return path

        agent = pe("agent", b"agent fixture")
        expected = hashlib.sha256(agent.read_bytes()).hexdigest()
        client = pe("client", self.origin.encode() + expected.encode())
        installer = pe("installer", b"fixture")
        target = self.root / "release"
        for invalid in ["f" * 64, ""]:
            with self.assertRaises(ValueError):
                stage(target, self.origin, client, installer, agent, invalid)
        stage(target, self.origin, client, installer, agent, expected)
        self.assertEqual(artifact(target, "request-help.exe", self.origin).read_bytes(), client.read_bytes())
        with self.assertRaises(ValueError):
            artifact(target, "meshagent.exe", "https://other.example.test")
        with self.assertRaises(FileExistsError):
            stage(target, self.origin, client, installer, agent, expected)
        client.write_bytes(client.read_bytes() + MAGIC)
        with self.assertRaises(ValueError):
            stage(self.root / "other", self.origin, client, installer, agent, expected)

    def test_edge_refresh_checks_both_trust_stores_and_broker(self):
        now = time.time()
        cert = self.root / "cloudflare-edge.crt"
        cert.write_bytes(b"old")
        service = Mock(control_url="wss://mesh/control.ashx")
        env = {
            "EDGE_CERT_DIR": str(self.root),
            "WEBSOCKET_CLIENT_CA_BUNDLE": "private-ca.pem",
            "DATABASE_PATH": str(self.root / "db"),
            "MAINTENANCE": "1",
        }
        with patch.dict(os.environ, env), patch("request_help.readiness.peer_certificate") as peer:
            peer.return_value = (b"new", now + 40 * 86400)
            with self.assertLogs(level=logging.WARNING):
                refresh(self.origin, service)
            self.assertEqual(cert.read_bytes(), b"new")
            self.assertEqual(peer.call_args_list[0].args, ("support.example.test",))
            self.assertEqual(peer.call_args_list[1].args, ("mesh", 443, "private-ca.pem"))
            service.command.assert_called_once_with("nodes")
            check()
            peer.side_effect = OSError("failed to verify certificate")
            with self.assertRaises(OSError):
                refresh(self.origin, service)
            self.assertEqual(cert.read_bytes(), b"new")
            os.utime(self.root / "maintenance.ok", (now - 260, now - 260))
            with self.assertRaises(SystemExit):
                check()

    def test_private_viewer_rewrites_only_valid_shares(self):
        mesh = Mesh("wss://mesh/control.ashx", "https://tail.example.test:444", "test", "test")
        reply = {"url": "https://mesh/sharing?c=fixture", "publicid": "share"}
        with patch.object(mesh, "command", return_value=reply) as command:
            for method, args, protocol, consent in [
                (mesh.create, (True,), 2, 73),
                (mesh.create, (False,), 2, 65),
                (mesh.create_files, (), 4, 36),
            ]:
                _, url = method("node", 99999, *args)
                self.assertEqual(url, "https://tail.example.test:444/sharing?c=fixture")
                self.assertEqual(
                    (command.call_args.kwargs["p"], command.call_args.kwargs["consent"]), (protocol, consent)
                )
            reply["url"] = "https://mesh/"
            with self.assertRaises(MeshError):
                mesh.create_files("node", 99999)
        with self.assertRaises(ValueError):
            Mesh("wss://mesh/control.ashx", "https://viewer.example.test/other", "test", "test")

    def test_node_removal_requires_an_acknowledgement(self):
        mesh = Mesh("wss://mesh/control.ashx", self.origin, "test", "test")
        with patch.object(mesh, "command", return_value={"removed": None}):
            mesh.remove("node", "share")
        with patch.object(mesh, "command", return_value={}), self.assertRaises(MeshError):
            mesh.remove("node", "share")
        with (
            patch("request_help.mesh.websocket.create_connection") as connect,
            patch("request_help.mesh.uuid.uuid4", return_value=Mock(hex="test")),
        ):
            connect.return_value.recv.return_value = (
                '{"action":"deviceShares","result":"Invalid node id","responseid":"test"}'
            )
            with self.assertRaises(MissingNode):
                mesh.remove("node", "share")
            self.assertEqual(connect.call_args.kwargs["redirect_limit"], 0)
            connect.return_value.close.assert_called_once()
