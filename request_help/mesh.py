"""Narrow client for the MeshCentral control protocol."""
import base64
import json
import time
import uuid
from urllib.parse import urlsplit

import websocket


class MeshError(Exception):
    pass


class Mesh:
    def __init__(self, control_url, viewer_origin, username, password, edge_password=None):
        if urlsplit(control_url).scheme != "wss" or urlsplit(viewer_origin).scheme != "https":
            raise ValueError("MeshCentral endpoints require TLS")
        self.control_url = control_url
        self.viewer_origin = viewer_origin.rstrip("/")
        self.auth = ",".join(
            base64.b64encode(part.encode()).decode() for part in (username, password)
        )
        self.headers = {"x-meshauth": self.auth}
        if edge_password is not None:
            basic = base64.b64encode(f"owner:{edge_password}".encode()).decode()
            self.headers["Authorization"] = f"Basic {basic}"

    def command(self, action, **fields):
        response_id = uuid.uuid4().hex
        socket = None
        try:
            socket = websocket.create_connection(
                self.control_url, timeout=4, header=self.headers,
                redirect_limit=0, suppress_origin=True,
            )
            socket.send(json.dumps(dict(fields, action=action, responseid=response_id)))
            deadline = time.monotonic() + 4
            for _ in range(64):
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                socket.settimeout(remaining)
                response = json.loads(socket.recv())
                if response.get("responseid") == response_id:
                    if response.get("result", "ok") not in ("ok", "OK"):
                        raise MeshError("MeshCentral rejected the operation")
                    return response
        except (OSError, websocket.WebSocketException, ValueError, TypeError):
            raise MeshError("MeshCentral is unavailable") from None
        finally:
            if socket is not None:
                socket.close(timeout=0)
        raise MeshError("MeshCentral did not acknowledge the operation")

    def online_node(self, group, pinned):
        nodes = self.command("nodes", meshid=group).get("nodes", {}).get(group, [])
        if len(nodes) != 1 or (pinned and nodes[0].get("_id") != pinned):
            return None
        return nodes[0].get("_id") if int(nodes[0].get("conn", 0)) & 1 else None

    def create(self, node, expires, attended):
        response = self.command(
            "createDeviceShareLink", nodeid=node, guestname="Dovie", p=2,
            consent=73 if attended else 65, start=int(time.time()), end=expires,
        )
        url = urlsplit(response.get("url", ""))
        public_id = response.get("publicid")
        if url.path != "/sharing" or not url.query.startswith("c=") or not public_id:
            raise MeshError("MeshCentral returned an unexpected share")
        return public_id, f"{self.viewer_origin}/sharing?{url.query}"

    def remove(self, node, share):
        self.command("removeDeviceShare", nodeid=node, publicid=share)
