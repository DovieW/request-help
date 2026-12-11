import argparse
import logging
import os
import time
from pathlib import Path
from urllib.parse import urlsplit

from waitress import serve

from .app import maintenance, make_app
from .mesh import Mesh


def secret(name):
    value = Path(os.environ[name + "_FILE"]).read_text().strip()
    if len(value) < 32:
        raise ValueError(f"{name} should be a random secret of at least 32 characters")
    return value


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("surface", choices=["public", "private", "maintenance"])
    args = parser.parse_args()
    os.umask(0o077)
    public = args.surface == "public"
    settings = {
        "database": os.environ["DATABASE_PATH"],
        "public_origin": os.environ["PUBLIC_ORIGIN"].rstrip("/"),
    }
    if public:
        settings["agent_assets"] = os.environ.get("AGENT_ASSETS")
    if not public:
        settings["private_origin"] = os.environ["PRIVATE_ORIGIN"].rstrip("/")
        settings.update(owner_password=secret("OWNER_PASSWORD"),
                        session_key=secret("SESSION_KEY"), feed_token=secret("FEED_TOKEN"))
    for key, value in settings.items():
        if key.endswith("_origin"):
            parsed = urlsplit(value)
            if parsed.scheme != "https" or not parsed.hostname or parsed.path or parsed.query or parsed.fragment:
                raise ValueError(f"{key} must be an HTTPS origin")
    mesh = None
    if not public and os.environ.get("MESH_CONTROL_URL"):
        mesh = Mesh(os.environ["MESH_CONTROL_URL"], os.environ["MESH_VIEWER_ORIGIN"],
                    os.environ["MESH_USER"], secret("MESH_PASSWORD"),
                    settings["owner_password"])
    app = make_app("public" if public else "private", settings, mesh)
    if args.surface == "maintenance":
        while True:
            try:
                maintenance(app)
            except Exception:
                logging.exception("Maintenance pass failed")
            time.sleep(5)
    else:
        serve(app, host=os.environ.get("BIND_HOST", "127.0.0.1"),
              port=int(os.environ.get("PORT", 8080)), threads=4,
              max_request_body_size=8192, connection_limit=48, channel_timeout=15)


if __name__ == "__main__":
    main()
