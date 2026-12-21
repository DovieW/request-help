"""Private group provisioning and per-invite portable Windows downloads."""

import base64
import hashlib
import json
import logging
import re
import secrets
import shutil
import tempfile
from pathlib import Path
from urllib.parse import urlsplit

from .mesh import MeshError

logger = logging.getLogger(__name__)

# The footer contains a single-use claim. It never supplies a server address,
# command line, MeshCentral identity, or reusable device credential.
MAGIC = b"REQUEST-HELP-INVITE:1\n"
TICKET = re.compile(r"[A-Za-z0-9_-]{43}\Z")
# Avoid 0/O and 1/I/L when reading from a phone.
CODE_ALPHABET = "23456789ABCDEFGHJKMNPQRSTUVWXYZ"
GROUP = re.compile(r"mesh//[a-zA-Z0-9@$_-]{32,128}\Z")
PLATFORM = "windows-x86_64"
# Remote control + guest shares. Explicitly deny terminal, AMT, registry and software.
BRIDGE_RIGHTS = 8 | 524288 | 512 | 2048 | 4194304 | 8388608


def code_hash(value):
    if not isinstance(value, str) or len(value) > 32 or not value.isascii():
        return None
    code = value.replace("-", "").replace(" ", "").upper()
    if len(code) != 8 or any(c not in CODE_ALPHABET for c in code):
        return None
    return hashlib.sha256(b"invite-code:" + code.encode("ascii")).hexdigest()


def issue_code(db, device):
    for _ in range(5):
        code = "".join(secrets.choice(CODE_ALPHABET) for _ in range(8))
        if db.execute(
            "INSERT INTO invite_codes(device,code_hash) VALUES (?,?) ON CONFLICT(code_hash) DO NOTHING",
            (device, code_hash(code)),
        ).rowcount:
            return code[:4] + "-" + code[4:]
    raise RuntimeError("Could not allocate a unique invitation code")


def file_hash(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def artifact(root, name, origin):
    if not root:
        raise FileNotFoundError("No client package is staged")
    root = Path(root)
    manifest = json.loads((root / "release.json").read_text())
    path = root / name
    if manifest.get("origin") != origin or not 0 < path.stat().st_size < 32 * 1024 * 1024:
        raise ValueError("Wrong client release")
    if file_hash(path) != manifest["files"][name]:
        raise ValueError("Unexpected client package")
    return path


def personalize(path, ticket):
    if not TICKET.fullmatch(ticket):
        raise ValueError("Invalid invitation")
    content = path.read_bytes()
    if not content.startswith(b"MZ") or content.endswith(MAGIC):
        raise ValueError("Expected a clean Windows template")
    payload = content + ticket.encode("ascii")
    return payload + hashlib.sha256(payload).digest() + MAGIC


class Provisioner:
    """An ordinary MeshCentral user owns only groups it creates for this service."""

    def __init__(self, mesh, bridge_user, origin, assets, release, server_id):
        self.mesh = mesh
        self.bridge = bridge_user
        self.assets = Path(assets)
        self.release = Path(release)
        self.origin = origin
        self.host = urlsplit(origin).hostname
        if not self.host or not re.fullmatch(r"[A-Za-z0-9.-]+", self.host):
            raise ValueError("A public hostname is required")
        if not re.fullmatch(r"[a-fA-F0-9]{96}", server_id):
            raise ValueError("Expected the verified MeshCentral agent server ID")
        self.server_id = server_id

    def create(self, device):
        if not re.fullmatch("[a-f0-9]{32}", device):
            raise ValueError("Bad device identifier")
        artifact(self.release, "request-help.exe", self.origin)
        agent = artifact(self.release, "meshagent.exe", self.origin)
        # Use opaque group names. People's names and request notes stay in the inbox.
        reply = self.mesh.command("createmesh", meshname="Support " + device, meshtype=2)
        group = reply.get("meshid", "")
        if not GROUP.fullmatch(group):
            raise MeshError("No new MeshCentral group")
        try:
            self.mesh.command("addmeshuser", meshid=group, meshadmin=BRIDGE_RIGHTS, usernames=[self.bridge])
            raw = base64.b64decode(group.split("/")[-1], altchars=b"@$", validate=True)
            if len(raw) != 48:
                raise ValueError("Bad group identifier")
            config = (
                f"MeshName=Request Help\nMeshType=2\nMeshID=0x{raw.hex()}\n"
                f"ServerID={self.server_id}\nMeshServer=wss://{self.host}:443/agent.ashx\n"
            )
            with tempfile.TemporaryDirectory(dir=self.assets) as folder:
                target = Path(folder) / PLATFORM
                target.mkdir(mode=0o700)
                binary, settings = target / "meshagent.exe", target / "meshagent.msh"
                shutil.copyfile(agent, binary)
                settings.write_text(config, encoding="ascii")
                (target / "manifest.json").write_text(
                    json.dumps(
                        {
                            "binary_sha256": file_hash(binary),
                            "config_sha256": file_hash(settings),
                            "args": ["connect"],
                        }
                    )
                )
                final = self.assets / device
                final.mkdir(mode=0o700)
                target.rename(final / PLATFORM)
        except BaseException:
            self.remove(device, group)
            raise
        return group

    def remove(self, device, group):
        if not re.fullmatch("[a-f0-9]{32}", device) or not GROUP.fullmatch(group):
            raise ValueError("Invalid managed device")
        try:
            self.mesh.command("deletemesh", meshid=group)
        except MeshError:
            # It is safe to finish cleanup after a lost acknowledgement only
            # when the provisioner's own inventory confirms the group is gone.
            groups = self.mesh.command("meshes").get("meshes")
            if not isinstance(groups, list) or any(g.get("_id") == group for g in groups):
                raise
        folder = self.assets / device
        if folder.is_dir():
            shutil.rmtree(folder)


def maintain_groups(store, provisioner, stamp):
    """Move repeat users to fresh groups and retire only app-owned groups."""
    with store.transaction(write=False) as db:
        idle = db.execute(
            "SELECT * FROM devices d WHERE (disabled=1 OR rotate=1) AND managed=1 "
            "AND NOT EXISTS(SELECT 1 FROM shares WHERE device=d.id) "
            "AND NOT EXISTS(SELECT 1 FROM opening WHERE device=d.id) "
            "AND NOT EXISTS(SELECT 1 FROM grants WHERE device=d.id) LIMIT 5"
        ).fetchall()
    for row in idle:
        group, key = row["mesh_group"], row["asset_key"] or row["id"]
        if row["disabled"]:
            with store.transaction() as db:
                db.execute("DELETE FROM requests WHERE device=?", (row["id"],))
                if db.execute(
                    "DELETE FROM devices WHERE id=? AND disabled=1 AND mesh_group=?", (row["id"], group)
                ).rowcount:
                    db.execute("INSERT INTO retiring(mesh_group,asset_key) VALUES (?,?)", (group, key))
            continue
        replacement = secrets.token_hex(16)
        try:
            new_group = provisioner.create(replacement)
        except (MeshError, OSError, KeyError, ValueError, TypeError):
            logger.warning("Waiting to prepare the next support group")
            continue
        with store.transaction() as db:
            changed = db.execute(
                "UPDATE devices SET mesh_group=?,mesh_node=NULL,asset_key=?,rotate=0 "
                "WHERE id=? AND rotate=1 AND disabled=0 AND mesh_group=?",
                (new_group, replacement, row["id"], group),
            ).rowcount
            # A concurrent removal must also retire the unused replacement.
            db.execute(
                "INSERT INTO retiring(mesh_group,asset_key) VALUES (?,?)",
                (group, key) if changed else (new_group, replacement),
            )

    with store.transaction() as db:
        queue = db.execute(
            "SELECT * FROM retiring WHERE retry_at<=? ORDER BY retry_at LIMIT 8", (stamp,)
        ).fetchall()
        db.executemany(
            "UPDATE retiring SET retry_at=? WHERE mesh_group=?",
            [(stamp + 30, row["mesh_group"]) for row in queue],
        )
    for row in queue:
        try:
            provisioner.remove(row["asset_key"], row["mesh_group"])
        except (MeshError, OSError, ValueError):
            logger.warning("Managed group cleanup is pending")
            continue
        with store.transaction() as db:
            db.execute("DELETE FROM retiring WHERE mesh_group=?", (row["mesh_group"],))
