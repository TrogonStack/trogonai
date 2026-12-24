"""Inspect an isolated supported Atlas packet through its existing owning adapter."""

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import design


def main():
    directory, project, expected_issuer = sys.argv[1:]
    state = Path(directory)
    if shutil.which("openssl") is None:
        return 4
    try:
        version = design.run(["openssl", "version"]).decode().strip()
    except (OSError, ValueError, subprocess.SubprocessError):
        return 4
    actual = design.issuer_digest(state / "issuer.pem")
    if actual != expected_issuer:
        return 3
    reference = design.verify(state, project)
    print(json.dumps({"design_ref": reference, "issuer_digest": actual, "openssl_version": version}, sort_keys=True))
    return 0


if __name__ == "__main__":
    os.umask(0o077)
    try:
        code = main()
    except Exception:
        code = 1
    sys.exit(code)
