import argparse
import logging
import os
import sqlite3
import time
from pathlib import Path
from urllib.parse import urlsplit

from waitress import serve

from .app import maintenance, make_app
from .invitations import Provisioner
from .mesh import Mesh, MeshError
from .readiness import check, refresh


def secret(name):
    value = Path(os.environ[name + "_FILE"]).read_text().strip()
    if len(value) < 32:
        raise ValueError(f"{name} should be a random secret of at least 32 characters")
    return value


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("surface", choices=["public", "private", "maintenance", "check"])
    args = parser.parse_args()
    os.umask(0o077)
    if args.surface == "check":
        check()
        return
    public = args.surface == "public"
    settings = {
        "database": os.environ["DATABASE_PATH"],
        "public_origin": os.environ["PUBLIC_ORIGIN"].rstrip("/"),
    }
    settings["agent_assets"] = os.environ.get("AGENT_ASSETS")
    settings["release"] = os.environ.get("CLIENT_RELEASE")
    if not public:
        settings["private_origin"] = os.environ["PRIVATE_ORIGIN"].rstrip("/")
        settings.update(
            owner_password=secret("OWNER_PASSWORD"),
            session_key=secret("SESSION_KEY"),
            feed_token=secret("FEED_TOKEN"),
        )
    for key, value in settings.items():
        if key.endswith("_origin"):
            parsed = urlsplit(value)
            if (
                parsed.scheme != "https"
                or not parsed.hostname
                or parsed.username is not None
                or parsed.path
                or parsed.query
                or parsed.fragment
            ):
                raise ValueError(f"{key} must be an HTTPS origin")
    mesh = None
    if not public and os.environ.get("MESH_CONTROL_URL"):

        def bridge(user, password):
            return Mesh(
                os.environ["MESH_CONTROL_URL"],
                os.environ["MESH_VIEWER_ORIGIN"],
                user,
                password,
                settings["owner_password"] if os.getenv("MESH_BASIC") == "1" else None,
            )

        mesh = bridge(os.environ["MESH_USER"], secret("MESH_PASSWORD"))
        if os.getenv("PROVISION_USER"):
            provision = bridge(os.environ["PROVISION_USER"], secret("PROVISION_PASSWORD"))
            settings["provisioner"] = Provisioner(
                provision,
                os.environ["MESH_USER"],
                settings["public_origin"],
                settings["agent_assets"],
                settings["release"],
                secret("MESH_SERVER_ID"),
            )
    app = make_app("public" if public else "private", settings, mesh)
    if args.surface == "maintenance":
        next_check = 0
        while True:
            try:
                maintenance(app)
                if time.monotonic() >= next_check:
                    refresh(settings["public_origin"], mesh)
                    next_check = time.monotonic() + 180
            except (MeshError, sqlite3.Error, OSError, RuntimeError, ValueError) as error:
                # Never log exception details containing private endpoint or agent data.
                logging.getLogger(__name__).error(
                    "Support maintenance failed (%s). Check database and TLS readiness.", type(error).__name__
                )
                next_check = time.monotonic() + 20
            time.sleep(5)
    else:
        serve(
            app,
            host=os.environ.get("BIND_HOST", "127.0.0.1"),
            port=int(os.environ.get("PORT", "8080")),
            threads=4,
            max_request_body_size=8192,
            connection_limit=48,
            channel_timeout=15,
        )


if __name__ == "__main__":
    main()
