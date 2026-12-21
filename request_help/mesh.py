"""Narrow client for the MeshCentral control protocol."""

import base64
import json
import time
import uuid
from urllib.parse import urlsplit

import websocket


class MeshError(Exception):
    pass


class MissingNode(MeshError):
    """A temporary agent was removed before its share could be revoked."""


class Mesh:
    def __init__(self, control_url, viewer_origin, username, password, edge_password=None):
        viewer = urlsplit(viewer_origin)
        if (
            urlsplit(control_url).scheme != "wss"
            or viewer.scheme != "https"
            or not viewer.hostname
            or viewer.username is not None
            or viewer.path not in ("", "/")
            or viewer.query
            or viewer.fragment
            or any(ch in viewer_origin for ch in " ;\r\n\t")
        ):
            raise ValueError("MeshCentral endpoints require TLS")
        self.control_url = control_url
        self.viewer_origin = viewer_origin.rstrip("/")
        self.auth = ",".join(base64.b64encode(part.encode()).decode() for part in (username, password))
        self.headers = {"x-meshauth": self.auth}
        if edge_password is not None:
            basic = base64.b64encode(f"owner:{edge_password}".encode()).decode()
            self.headers["Authorization"] = f"Basic {basic}"

    def command(self, action, **fields):
        response_id = uuid.uuid4().hex
        socket = None
        try:
            socket = websocket.create_connection(
                self.control_url,
                timeout=4,
                header=self.headers,
                redirect_limit=0,
                suppress_origin=True,
            )
            socket.send(json.dumps(dict(fields, action=action, responseid=response_id)))
            deadline = time.monotonic() + 4
            for _ in range(64):
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                socket.settimeout(remaining)
                response = json.loads(socket.recv())
                if not isinstance(response, dict):
                    continue
                if response.get("responseid") == response_id:
                    if action == "addmeshuser":
                        if response.get("success") != 1 or response.get("failed"):
                            raise MeshError("MeshCentral did not grant the bridge access")
                        return response
                    if (
                        action == "removeDeviceShare"
                        and response.get("action") == "deviceShares"
                        and response.get("result") == "Invalid node id"
                    ):
                        raise MissingNode("The temporary node is gone")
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
        return self.match_node(nodes, pinned)

    @staticmethod
    def match_node(nodes, pinned):
        if len(nodes) != 1 or (pinned and nodes[0].get("_id") != pinned):
            return None
        return nodes[0].get("_id") if int(nodes[0].get("conn", 0)) & 1 else None

    def create(self, node, expires, attended):
        # Notification and toolbar. Attended connections also require the native prompt.
        return self._share(node, expires, 2, 73 if attended else 65)

    def create_files(self, node, expires):
        # A distinct Files-only share, always notify (4) and prompt (32).
        return self._share(node, expires, 4, 36)

    def _share(self, node, expires, protocol, consent):
        response = self.command(
            "createDeviceShareLink",
            nodeid=node,
            guestname="Dovie",
            p=protocol,
            consent=consent,
            start=int(time.time()),
            end=expires,
        )
        url = urlsplit(response.get("url", ""))
        public_id = response.get("publicid")
        if url.path != "/sharing" or not url.query.startswith("c=") or not public_id:
            raise MeshError("MeshCentral returned an unexpected share")
        return public_id, f"{self.viewer_origin}/sharing?{url.query}"

    def remove(self, node, share):
        reply = self.command("removeDeviceShare", nodeid=node, publicid=share)
        # v1.3.2 acknowledges with a document or null if it was already gone.
        if "removed" not in reply or reply["removed"] is False:
            raise MeshError("Removal was not acknowledged")
