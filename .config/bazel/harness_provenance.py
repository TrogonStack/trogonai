"""Writes the provenance record the harness component tests read beside the artifacts.

`tests/support/artifacts.rs` in the host crate holds an artifact to the digest
recorded here and the `wit/` tree to the digest of the tree its own bindings were
generated from. Bazel builds the components and the tests from the same inputs in
one invocation, so the record is made from the files Bazel handed this action,
not from a checkout's git state.
"""

import argparse
import hashlib
import json
from pathlib import Path


def digest(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", required=True)
    parser.add_argument("--wit", action="append", default=[], help="a file of the wit tree, as a path under rsworkspace/")
    parser.add_argument("--wit-root", required=True, help="the directory the wit paths are relative to")
    parser.add_argument("--artifact", action="append", default=[], help="NAME=PATH")
    args = parser.parse_args()

    root = Path(args.wit_root)
    # Every file under wit/, in byte order of its path, digested as the lines
    # `<sha256>  <path>` that sha256sum prints; the host crate computes the same.
    lines = sorted(
        (relative, digest(Path(path).read_bytes()))
        for path in args.wit
        for relative in [Path(path).relative_to(root).as_posix()]
    )
    if not lines:
        raise SystemExit("harness provenance: the wit tree is empty")
    wit_sha256 = digest("".join(f"{sha}  {relative}\n" for relative, sha in lines).encode())

    artifacts = {}
    for entry in args.artifact:
        name, _, path = entry.partition("=")
        artifacts[name] = digest(Path(path).read_bytes())
    record = {
        "builder": "bazel",
        "target": "wasm32-unknown-unknown",
        "profile": "release",
        "wit_sha256": wit_sha256,
        "artifacts": dict(sorted(artifacts.items())),
    }
    Path(args.output).write_text(json.dumps(record, indent=2) + "\n")


if __name__ == "__main__":
    main()
