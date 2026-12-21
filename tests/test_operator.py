"""Tests for the private, read-only desktop notification consumer."""

import json
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, mock

from tools import notify_owner


class NotificationTests(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.origin = "https://inbox.example.test:8443"
        (self.folder / "origin").write_text(self.origin)
        self.token = self.folder / "feed_token"
        self.token.write_text("f" * 48)
        self.token.chmod(0o600)

    def test_cursor_advances_only_after_delivery(self):
        marker = self.folder / "cursor"
        with (
            mock.patch.object(notify_owner, "batch", side_effect=[(1, 7), (2, 10), (2, 10), (0, 10)]),
            mock.patch.object(notify_owner, "notify") as show,
        ):
            self.assertEqual(notify_owner.poll(self.folder, baseline=True), 1)
            show.assert_not_called()
            self.assertEqual(marker.read_text(), "7")
            show.side_effect = OSError("No session bus")
            with self.assertRaises(OSError):
                notify_owner.poll(self.folder)
            self.assertEqual(marker.read_text(), "7")
            show.side_effect = None
            self.assertEqual(notify_owner.poll(self.folder), 2)
            self.assertEqual(marker.read_text(), "10")
            self.assertEqual(notify_owner.poll(self.folder), 0)
            self.assertEqual(show.call_count, 2)
            show.assert_called_with(self.origin, 2)

    def test_rejects_shared_secret_file_and_other_origins(self):
        self.token.chmod(0o644)
        with self.assertRaises(PermissionError):
            notify_owner.load_settings(self.folder)
        self.token.chmod(0o600)
        (self.folder / "origin").write_text("http://inbox.example.test")
        with self.assertRaises(ValueError):
            notify_owner.load_settings(self.folder)
        with mock.patch.object(notify_owner, "build_opener") as opener:
            reply = opener.return_value.open.return_value.__enter__.return_value
            reply.read.return_value = json.dumps(
                {
                    "events": [{"id": 10, "type": "support.requested", "inbox_path": "https://example.test"}],
                    "next_cursor": 10,
                }
            ).encode()
            with self.assertRaises(ValueError):
                notify_owner.batch(self.origin, "unused", 3)

    def test_opens_private_inbox_only_on_user_click(self):
        with (
            mock.patch.object(notify_owner, "desktop_notification") as action,
            mock.patch("subprocess.Popen") as browser,
        ):
            action.return_value = False
            notify_owner.notify(self.origin, 1)
            browser.assert_not_called()
            action.return_value = True
            notify_owner.notify(self.origin, 2)
            self.assertEqual(browser.call_args.args[0], ["xdg-open", self.origin + "/inbox"])
            self.assertNotIn(self.token.read_text(), str(action.call_args))

    def test_passive_fallback_does_not_retry_unsupported_actions(self):
        with (
            mock.patch.dict(sys.modules, {"gi": None}),
            mock.patch("subprocess.run") as command,
            mock.patch("subprocess.Popen") as browser,
        ):
            notify_owner.notify(self.origin, 1)
            command.assert_called_once()
            self.assertNotIn("--action", str(command.call_args))
            self.assertNotIn(self.origin, str(command.call_args))
            browser.assert_not_called()

    def test_desktop_only_accepts_clicks_on_its_own_notification(self):
        repository = mock.MagicMock()
        proxy = repository.Gio.DBusProxy.new_for_bus_sync.return_value
        loop = repository.GLib.MainLoop.return_value
        for signal, payload, expected in (
            ("NotificationClosed", (7, 1), False),
            ("NotificationClosed", (7, 2), False),
            ("ActionInvoked", (8, "inbox"), False),
            ("ActionInvoked", (7, "default"), False),
            ("ActionInvoked", (7, "inbox"), True),
        ):
            with (
                self.subTest(signal=signal, payload=payload),
                mock.patch.dict(sys.modules, {"gi": mock.Mock(), "gi.repository": repository}),
            ):
                proxy.call_sync.return_value.unpack.side_effect = [(["actions"],), (7,)]
                event = mock.Mock()
                event.unpack.return_value = payload
                loop.run.side_effect = lambda name=signal, args=event: proxy.connect.call_args.args[1](
                    proxy, "", name, args
                )
                self.assertIs(notify_owner.desktop_notification("Test"), expected)
                args = repository.GLib.Variant.call_args.args[1]
                self.assertEqual(args[5], ["inbox", "Open support inbox"])
                self.assertEqual(args[-1], 25000)
