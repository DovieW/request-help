"""Validate and stage one clean unsigned family build for the invitation service."""

import argparse
import hashlib
import json
import os
import re
import struct
import tempfile
from pathlib import Path
from urllib.parse import urlsplit


def read_pe(path, machines):
    if not 128 <= path.stat().st_size < 32 * 1024 * 1024:
        raise ValueError(f"Unexpected package size for {path.name}")
    data = path.read_bytes()
    pe = int.from_bytes(data[60:64], "little")
    if (
        not data.startswith(b"MZ")
        or pe + 6 > len(data)
        or data[pe : pe + 4] != b"PE\0\0"
        or struct.unpack_from("<H", data, pe + 4)[0] not in machines
    ):
        raise ValueError(f"Unexpected Windows binary for {path.name}")
    if data.endswith(b"REQUEST-HELP-INVITE:1\n"):
        raise ValueError("A personalized copy cannot be staged as a release")
    return data


def stage(root, origin, client, installer, agent, expected):
    parsed = urlsplit(origin)
    if (
        not parsed.hostname
        or origin != "https://" + parsed.hostname
        or not re.fullmatch(r"[a-z0-9.-]+", parsed.hostname)
    ):
        raise ValueError("Use the HTTPS origin compiled into this build, without a trailing slash")
    if root.exists():
        raise FileExistsError("Stage into a fresh directory, then switch releases while idle")
    files = {
        "request-help.exe": read_pe(client, [0x8664]),
        "Request-Help-Windows-x64.exe": read_pe(installer, [0x14C, 0x8664]),
        "meshagent.exe": read_pe(agent, [0x8664]),
    }
    hashes = {name: hashlib.sha256(data).hexdigest() for name, data in files.items()}
    if hashes["meshagent.exe"] != expected:
        raise ValueError("The agent does not match the reviewed upstream binary")
    app = files["request-help.exe"]
    if origin.encode() not in app or expected.encode() not in app:
        raise ValueError("Build with REQUEST_HELP_ORIGIN and REQUEST_HELP_AGENT_SHA256")
    if any(lib in app.lower() for lib in [b"libwinpthread-1.dll", b"libgcc_s_seh-1.dll", b"libstdc++-6.dll"]):
        raise ValueError("This executable requires a separate MinGW runtime")
    with tempfile.TemporaryDirectory(dir=root.parent) as temp:
        folder = Path(temp) / "release"
        folder.mkdir(mode=0o700)
        for name, blob in files.items():
            (folder / name).write_bytes(blob)
        (folder / "release.json").write_text(json.dumps({"origin": origin, "files": hashes}, indent=2))
        folder.rename(root)
    return hashes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--origin", required=True)
    parser.add_argument("--client", required=True, type=Path)
    parser.add_argument("--installer", required=True, type=Path)
    parser.add_argument("--agent", required=True, type=Path)
    parser.add_argument("--agent-sha256", required=True)
    args = parser.parse_args()
    os.umask(0o077)
    print(
        json.dumps(stage(args.root, args.origin, args.client, args.installer, args.agent, args.agent_sha256))
    )


if __name__ == "__main__":
    main()
