"""Run rustfmt over the `.rs` files that `include!` pulls in.

`cargo fmt` only follows `mod` declarations, so a file reached through
`include!("...")` is never formatted. The Bazel rustfmt aspect checks those
files, and until this check existed they first failed in CI's `verify`. Files
whose first line says `@generated` are skipped, as in
`.config/bazel/rustfmt_check.sh`. Only string-literal paths are followed;
`include!(concat!(env!("OUT_DIR"), ...))` points into a build directory.
"""

import re
import subprocess
import sys
from pathlib import Path

DEFAULT_EDITION = "2024"
INCLUDE = re.compile(r'\binclude!\(\s*"([^"]+)"\s*,?\s*\)')
EDITION = re.compile(r'^edition\s*=\s*"([^"]+)"', re.MULTILINE)


def is_generated(path):
    with path.open(encoding="utf-8", errors="replace") as source:
        return "@generated" in source.readline()


def edition_of(path, root):
    """The edition of the crate holding `path`: its nearest Cargo.toml."""
    for directory in path.parents:
        manifest = directory / "Cargo.toml"
        if manifest.is_file():
            found = EDITION.search(manifest.read_text(encoding="utf-8"))
            return found.group(1) if found else DEFAULT_EDITION
        if directory == root:
            break
    return DEFAULT_EDITION


def included_files(sources):
    """Every hand-written `.rs` file that some file in `sources` pulls in with `include!`.

    `sources` is every tracked `.rs` file, so a file included by an included
    file is found when that file's own text is scanned.
    """
    found = set()
    for source in sources:
        text = source.read_text(encoding="utf-8", errors="replace")
        for match in INCLUDE.finditer(text):
            target = (source.parent / match.group(1)).resolve()
            if target.suffix == ".rs" and target.is_file() and not is_generated(target):
                found.add(target)
    return found


def main(argv):
    root = Path(argv[1]).resolve()
    tracked = subprocess.run(
        ["git", "ls-files", "-z", "--", "*.rs"],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.split("\0")
    sources = [(root / name).resolve() for name in tracked if name]
    by_edition = {}
    for path in sorted(included_files(sources)):
        by_edition.setdefault(edition_of(path, root), []).append(str(path))
    status = 0
    for edition, files in sorted(by_edition.items()):
        command = ["rustfmt", "--config-path", str(root / "rustfmt.toml"), "--edition", edition, "--check"]
        status |= subprocess.run(command + files).returncode
    print("rustfmt checked {} include!d files".format(sum(map(len, by_edition.values()))), file=sys.stderr)
    return 1 if status else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
