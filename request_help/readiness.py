"""Validate the same TLS names the client, private viewer and broker will use."""

import http.client
import logging
import os
import socket
import ssl
import tempfile
import time
from pathlib import Path
from urllib.parse import urlsplit

logger = logging.getLogger(__name__)


def peer_certificate(name, port=443, cafile=None):
    ctx = ssl.create_default_context(cafile=cafile)
    with (
        socket.create_connection((name, port), timeout=6) as raw,
        ctx.wrap_socket(raw, server_hostname=name) as stream,
    ):
        expiry = ssl.cert_time_to_seconds(stream.getpeercert()["notAfter"])
        der = stream.getpeercert(binary_form=True)
    return ssl.DER_cert_to_PEM_cert(der).encode("ascii"), expiry


def refresh(origin, mesh):
    folder = os.environ.get("EDGE_CERT_DIR")
    if folder:
        # This trust store must be the container's public roots. The private CA
        # for the broker is deliberately scoped to its WebSocket connection.
        verified, expiry = peer_certificate(urlsplit(origin).hostname)
        path = Path(folder) / "cloudflare-edge.crt"
        if not path.exists() or path.read_bytes().strip() != verified.strip():
            with tempfile.NamedTemporaryFile(dir=folder, delete=False) as tmp:
                tmp.write(verified)
                os.fchmod(tmp.fileno(), 0o644)
            os.replace(tmp.name, path)
            logger.warning("Verified a new edge certificate. Check the next MeshAgent connection.")
        if expiry < time.time() + 7 * 86400:
            logger.warning("Edge TLS expires in less than a week.")
    if mesh is not None:
        endpoint = urlsplit(mesh.control_url)
        _, expiry = peer_certificate(
            endpoint.hostname, endpoint.port or 443, os.environ.get("WEBSOCKET_CLIENT_CA_BUNDLE")
        )
        if expiry < time.time() + 30 * 86400:
            logger.error("Renew the internal support certificate within 30 days.")
            raise RuntimeError("TLS renewal due")
        mesh.command("nodes")
    Path(os.environ["DATABASE_PATH"]).with_name("maintenance.ok").touch()


def check():
    """Docker health check. No public health route is needed at the tunnel."""
    if os.getenv("MAINTENANCE") == "1":
        path = Path(os.environ["DATABASE_PATH"]).with_name("maintenance.ok")
        if not path.exists() or time.time() - path.stat().st_mtime > 240:
            raise SystemExit(1)
        return
    origin = os.environ.get("PRIVATE_ORIGIN") or os.environ["PUBLIC_ORIGIN"]
    conn = http.client.HTTPConnection("127.0.0.1", int(os.environ.get("PORT", "8080")), timeout=4)
    try:
        conn.request("GET", "/healthz", headers={"Host": urlsplit(origin).netloc})
        if conn.getresponse().status != 200:
            raise SystemExit(1)
    finally:
        conn.close()
