#!/usr/bin/env python3
"""Read the private, event-only feed and offer to open the local support inbox."""

import argparse
import contextlib
import json
import os
import stat
import subprocess
import tempfile
import time
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def load_settings(folder):
    origin = (folder / "origin").read_text().strip()
    parsed = urlsplit(origin)
    if (
        parsed.scheme != "https"
        or not parsed.hostname
        or parsed.username is not None
        or parsed.path
        or parsed.query
        or parsed.fragment
    ):
        raise ValueError("Expected the private HTTPS origin")
    secret = folder / "feed_token"
    info = secret.lstat()
    if (
        not stat.S_ISREG(info.st_mode)
        or info.st_uid != os.getuid()
        or info.st_mode & 0o077
        or folder.stat().st_mode & 0o077
    ):
        raise PermissionError("Keep the feed token and its directory private")
    token = secret.read_text().strip()
    if len(token) < 32:
        raise ValueError("Expected a feed-only credential")
    return origin, token


def batch(origin, token, after):
    req = Request(
        f"{origin}/api/notifications?after={after}",
        headers={"Authorization": "Bearer " + token, "User-Agent": "RequestHelp-Notifier/0.2"},
    )
    with build_opener(NoRedirect()).open(req, timeout=10) as response:
        data = json.loads(response.read(32768))
    events = data["events"]
    cursor = after
    if not isinstance(events, list) or len(events) > 100:
        raise ValueError("Unexpected event list")
    for item in events:
        if (
            item.get("type") != "support.requested"
            or item.get("inbox_path") != "/inbox"
            or type(item.get("id")) is not int
            or item["id"] <= cursor
        ):
            raise ValueError("Unexpected notification")
        cursor = item["id"]
    if cursor != data["next_cursor"]:
        raise ValueError("Unexpected notification cursor")
    return len(events), cursor


def desktop_notification(title):
    """Return True only for a click on this notification's inbox action."""
    body = "Review it in your private inbox."
    try:
        from gi.repository import Gio, GLib
    except ImportError:
        # A passive notification is sufficient on desktops without PyGObject.
        # Some notify-send versions display a message but return an error when
        # asked for actions, causing the same notification to repeat.
        subprocess.run(
            ["notify-send", "--app-name=Request Help", "--icon=computer", "--expire-time=25000", title, body],
            timeout=10,
            check=True,
        )
        return False
    interface = "org.freedesktop.Notifications"
    loop = GLib.MainLoop()
    notification_id = None
    clicked = False

    def received(_proxy, _sender, name, args):
        nonlocal clicked
        if name not in ("ActionInvoked", "NotificationClosed"):
            return
        values = args.unpack()
        if len(values) != 2 or values[0] != notification_id:
            return
        if name == "ActionInvoked" and values[1] == "inbox":
            clicked = True
        loop.quit()

    try:
        proxy = Gio.DBusProxy.new_for_bus_sync(
            Gio.BusType.SESSION,
            Gio.DBusProxyFlags.DO_NOT_LOAD_PROPERTIES,
            None,
            interface,
            "/org/freedesktop/Notifications",
            interface,
            None,
        )
        flags = Gio.DBusCallFlags.NONE
        (capabilities,) = proxy.call_sync("GetCapabilities", None, flags, 5000, None).unpack()
        actions = ["inbox", "Open support inbox"] if "actions" in capabilities else []
        payload = GLib.Variant(
            "(susssasa{sv}i)", ("Request Help", 0, "computer", title, body, actions, {}, 25000)
        )
        handler = proxy.connect("g-signal", received)
        timeout = GLib.timeout_source_new(30000)
        try:
            (notification_id,) = proxy.call_sync("Notify", payload, flags, 5000, None).unpack()
            if actions:
                timeout.set_callback(lambda *_: loop.quit())
                timeout.attach(loop.get_context())
                loop.run()
        finally:
            timeout.destroy()
            proxy.disconnect(handler)
    except GLib.Error as error:
        raise OSError("Desktop notifications unavailable") from error
    return clicked


def notify(origin, count):
    title = "A support request arrived" if count == 1 else f"{count} support requests arrived"
    if desktop_notification(title):
        # Only open the local configured origin, never a URL from an event.
        subprocess.Popen(
            ["xdg-open", origin + "/inbox"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )


def poll(folder, baseline=False):
    origin, token = load_settings(folder)
    marker = folder / "cursor"
    after = int(marker.read_text()) if marker.exists() else 0
    if after < 0:
        raise ValueError("Invalid local cursor")
    total = 0
    for _ in range(10):
        count, cursor = batch(origin, token, after)
        total += count
        after = cursor
        if count < 100:
            break
    if total and not baseline:
        notify(origin, total)
    if total or not marker.exists():
        with tempfile.NamedTemporaryFile(dir=folder, mode="w", delete=False) as temp:
            temp.write(str(after))
        os.replace(temp.name, marker)
    return total


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, default=Path.home() / ".config/request-help-owner")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--baseline", action="store_true", help="Mark existing requests as seen and exit")
    mode.add_argument("--once", action="store_true", help="Check once and exit")
    args = parser.parse_args()
    os.umask(0o077)
    if args.baseline or args.once:
        print(json.dumps({"events": poll(args.directory, args.baseline)}))
        return
    delay = 10
    offline = False
    while True:
        try:
            poll(args.directory)
            if offline:
                print("Private inbox connection restored", flush=True)
            delay, offline = 10, False
        except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError):
            if not offline:
                print("Could not check the private inbox or show a notification. Retrying.", flush=True)
            delay, offline = min(delay * 2, 120), True
        time.sleep(delay)


if __name__ == "__main__":
    with contextlib.suppress(KeyboardInterrupt):
        main()
