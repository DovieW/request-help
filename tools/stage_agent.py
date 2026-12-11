"""Stage already verified, official MeshCentral enrollment files for one device."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("asset_root", type=Path)
    parser.add_argument("device")
    parser.add_argument("platform", choices=("windows-x86_64", "macos-x86_64",
                                              "macos-aarch64", "linux-x86_64"))
    parser.add_argument("binary", type=Path)
    parser.add_argument("config", type=Path)
    parser.add_argument("--argument", action="append", choices=("connect", "run"), default=[])
    args = parser.parse_args()
    if not re.fullmatch(r"[a-f0-9]{32}", args.device):
        parser.error("Invalid device ID")
    cfg = args.config.read_bytes()
    if not 1 <= len(cfg) <= 16384:
        parser.error("Invalid private MeshCentral settings")
    match = re.search(rb"(?im)^MeshServer=wss://[^/\s:]+(?::443)?/agent\.ashx\s*$", cfg)
    if not match:
        parser.error("MeshServer must use the support agent hostname on HTTPS port 443")
    os.umask(0o077)
    root = args.asset_root / args.device
    root.mkdir(parents=True, exist_ok=True)
    target = root / args.platform
    if target.exists():
        parser.error("Stage in a fresh asset tree, verify the roll-forward, then switch the mount")
    name = "meshagent.exe" if args.platform.startswith("windows") else "meshagent"
    with tempfile.TemporaryDirectory(dir=root, prefix="stage-") as scratch:
        staged = Path(scratch) / "agent"
        staged.mkdir()
        shutil.copyfile(args.binary, staged / name)
        (staged / "meshagent.msh").write_bytes(cfg)
        with (staged / name).open("rb") as binary:
            binary_sha = hashlib.file_digest(binary, "sha256").hexdigest()
        (staged / "manifest.json").write_text(json.dumps({
            "binary_sha256": binary_sha, "config_sha256": hashlib.sha256(cfg).hexdigest(),
            "args": args.argument,
        }))
        staged.rename(target)


if __name__ == "__main__":
    main()
