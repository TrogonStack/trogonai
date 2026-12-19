"""Install or validate the official pinned native Kani bundle."""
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
HOST = f"{platform.system()}-{platform.machine()}"
ASSET = PIN["platforms"].get(HOST)
ROOT = Path(os.environ.get("KANI_BUNDLE", HERE / ".tools" / f"kani-{PIN['kani']}")).resolve()
ARCHIVE = Path(os.environ.get("KANI_ARCHIVE", HERE / ".tools/bundle.tar.gz")).resolve()


def digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def check():
    if not ASSET:
        raise ValueError("No pinned Kani bundle for this host")
    if digest(ARCHIVE) != ASSET["sha256"]:
        raise ValueError("Kani archive checksum mismatch")
    prefix = f"kani-{PIN['kani']}/"
    with tarfile.open(ARCHIVE) as bundle:
        for member in bundle:
            if not member.name.startswith(prefix) or ".." in Path(member.name).parts:
                if member.name == prefix[:-1]:
                    continue
                raise ValueError("Unexpected Kani archive member")
            path = ROOT / member.name[len(prefix):]
            if member.isfile():
                with bundle.extractfile(member) as stream:
                    expected = hashlib.file_digest(stream, "sha256").hexdigest()
                if path.is_symlink() or digest(path) != expected:
                    raise ValueError("Installed Kani file differs from pinned archive")
            elif member.issym():
                if not path.is_symlink() or os.readlink(path) != member.linkname:
                    raise ValueError("Installed Kani link differs from pinned archive")
            elif not member.isdir():
                raise ValueError("Unsupported Kani archive member")
    actual = subprocess.check_output([ROOT / "bin/kani-driver", "--version"], text=True).strip()
    if actual != f"Kani Rust Verifier {PIN['kani']} (standalone)":
        raise ValueError("Kani version mismatch")
    compiler = subprocess.check_output(
        ["rustup", "run", PIN["rust_toolchain"], "rustc", "--version"], text=True).strip()
    if compiler != PIN["rustc"] or (ROOT / "rustc-version").read_text().strip() != compiler:
        raise ValueError("Pinned compiler mismatch")
    sysroot = subprocess.check_output(
        ["rustup", "run", PIN["rust_toolchain"], "rustc", "--print", "sysroot"], text=True).strip()
    if (ROOT / "toolchain").resolve() != Path(sysroot).resolve():
        raise ValueError("Kani toolchain link does not point to pinned rustc")
    return ROOT


def install():
    if not ASSET:
        raise ValueError("No pinned Kani bundle for this host")
    subprocess.run(["rustup", "toolchain", "install", PIN["rust_toolchain"], "--profile", "minimal",
                    "--component", "rustc-dev,rust-src,llvm-tools-preview"], check=True)
    ROOT.parent.mkdir(parents=True, exist_ok=True)
    ARCHIVE.parent.mkdir(parents=True, exist_ok=True)
    if not ARCHIVE.exists():
        name = f"kani-{PIN['kani']}-{ASSET['target']}.tar.gz"
        url = f"https://github.com/model-checking/kani/releases/download/kani-{PIN['kani']}/{name}"
        with urllib.request.urlopen(url, timeout=120) as response, ARCHIVE.open("wb") as stream:
            shutil.copyfileobj(response, stream)
    if digest(ARCHIVE) != ASSET["sha256"]:
        raise ValueError("Kani archive checksum mismatch")
    if not ROOT.exists():
        with tempfile.TemporaryDirectory(dir=ROOT.parent) as temporary:
            with tarfile.open(ARCHIVE) as bundle:
                bundle.extractall(temporary, filter="data")
            Path(temporary, f"kani-{PIN['kani']}").rename(ROOT)
    toolchain = ROOT / "toolchain"
    if not toolchain.exists() and not toolchain.is_symlink():
        sysroot = subprocess.check_output(
            ["rustup", "run", PIN["rust_toolchain"], "rustc", "--print", "sysroot"], text=True).strip()
        toolchain.symlink_to(sysroot, target_is_directory=True)
    check()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    if not parser.parse_args().check:
        install()
    check()
    print("Pinned native Kani bundle and compiler verified")
