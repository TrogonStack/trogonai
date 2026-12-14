"""Prepare the pinned extraction and checking tools for the scheduler."""
import argparse
import hashlib
import json
import os
import platform
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
PIN = json.loads((HERE / "toolchain.json").read_text())
ROOT = Path(os.environ.get("AENEAS_DIR", HERE / ".tools/aeneas")).expanduser().resolve()
RUST = PIN["rust_toolchain"]


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def check(root=ROOT):
    for tool in ("charon", "charon-driver"):
        path = root / tool
        if not path.is_file() or not os.access(path, os.X_OK):
            raise SystemExit(f"Missing {tool}. Run setup.py first.")
    for command, expected in (
        (["lean", "--version"], f"version {PIN['lean_version']},"),
        ([root / "charon", "version"], PIN["charon_revision"]),
    ):
        actual = subprocess.check_output(command, text=True, stderr=subprocess.STDOUT).strip()
        if expected not in actual:
            raise SystemExit(f"Expected {expected}, found {actual}")
    subprocess.run(["rustup", "run", RUST, "rustc", "--version"], check=True, stdout=subprocess.DEVNULL)
    return root


def unpack(asset, destination, scratch):
    url = f"https://github.com/AeneasVerif/aeneas/releases/download/{PIN['release']}/{asset['file']}"
    archive = scratch / "download"
    with urllib.request.urlopen(url, timeout=120) as response, archive.open("wb") as out:
        shutil.copyfileobj(response, out)
    if digest(archive) != asset["sha256"]:
        raise SystemExit(f"Checksum mismatch for {url}")
    destination.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive) as bundle:
        bundle.extractall(destination, filter="data")


def install():
    host = f"{platform.system()}-{platform.machine()}"
    assets = PIN["platforms"].get(host)
    if not assets:
        raise SystemExit(f"No pinned bundle for {host}")
    subprocess.run(["rustup", "toolchain", "install", RUST, "--profile", "minimal"], check=True)
    subprocess.run(["rustup", "component", "add", "--toolchain", RUST, "rustc-dev",
                    "llvm-tools", "rust-src", "rustfmt", "clippy"], check=True)
    ROOT.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT.parent) as tmp:
        scratch = Path(tmp)
        stage = scratch / "aeneas"
        unpack(assets["bundle"], stage, scratch)
        check(stage).rename(ROOT)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Check an existing installation")
    if not parser.parse_args().check and "AENEAS_DIR" not in os.environ and not ROOT.exists():
        install()
    print(check())
