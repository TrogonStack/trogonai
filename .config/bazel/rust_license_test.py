"""Check each Rust package's own SPDX expression and the bundled license texts."""

import argparse
import hashlib
import json
import os
import subprocess
import tomllib
from pathlib import Path

WORDING_CRATES = {
    "crates/harness/trogonai-harness-freehand",
    "crates/harness/trogonai-harness-pi",
}
# The identical MIT terms from the pinned tool descriptions, with both notices.
MIT_SHA256 = "2bfb68e5991664228b25ee4118bd95b94047ec61df7a6bef2ef26e584dac24a1"


def check_licenses(workspace, packages):
    root = workspace.parent
    apache = (root / "LICENSES/Apache-2.0.txt").read_bytes()
    mit = (root / "LICENSES/MIT.txt").read_bytes()
    if apache != (root / "LICENSE").read_bytes():
        yield "LICENSES/Apache-2.0.txt must match LICENSE byte for byte"
    if hashlib.sha256(mit).hexdigest() != MIT_SHA256:
        yield "LICENSES/MIT.txt must retain the FreeHand and Pi notices and MIT terms"

    if not packages:
        yield "cargo metadata listed no workspace members"
    for package in packages:
        manifest = Path(package["manifest_path"])
        crate = manifest.parent.relative_to(workspace).as_posix()
        expected = "Apache-2.0"
        if crate in WORDING_CRATES:
            expected = "Apache-2.0 AND MIT"
            wording = manifest.parent / "src/wording.rs"
            header = b"// SPDX-License-Identifier: MIT\n"
            if not wording.is_file() or not wording.read_bytes().startswith(header):
                yield f"{crate}/src/wording.rs must identify the MIT tool descriptions"
        # Metadata resolves inherited values, but standalone manifest readers cannot.
        declared = tomllib.loads(manifest.read_text())["package"].get("license")
        if declared != expected or package.get("license") != expected:
            yield f'{crate}/Cargo.toml must declare license = "{expected}"'


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--cargo", type=Path)
    parser.add_argument("--rustc", type=Path)
    args = parser.parse_args()

    # The Bazel runfile points back to the workspace containing the member crates.
    workspace = args.manifest.resolve().parent
    env = os.environ.copy()
    if args.rustc:
        env["RUSTC"] = str(args.rustc.absolute())
        env["CARGO_HOME"] = str(Path(env["TEST_TMPDIR"]) / "cargo-home")
    cargo = args.cargo.absolute() if args.cargo else "cargo"
    metadata = subprocess.check_output(
        [cargo, "metadata", "--no-deps", "--offline", "--format-version", "1"],
        cwd=workspace,
        env=env,
    )
    errors = list(check_licenses(workspace, json.loads(metadata)["packages"]))
    if errors:
        raise SystemExit("\n".join(errors))


if __name__ == "__main__":
    main()
