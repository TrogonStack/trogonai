"""Build pinned reference sources and validate their generated model catalog offline."""

import argparse
import hashlib
import io
import json
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
from pathlib import Path

from collect import IMAGE
from observe import PINS

HERE = Path(__file__).resolve().parent
CATALOG = "https://registry.npmjs.org/@earendil-works/pi-ai/-/pi-ai-1.9.1.tgz"
DIGEST = "83a9c4503dc4f46e427513bc80be7b63d00f4c1f7f465fbd9d307c6253745d75"


def catalog(target):
    with urllib.request.urlopen(CATALOG, timeout=45) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != DIGEST:
        raise ValueError("unexpected Pi catalog archive digest")
    target.mkdir()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        for member in archive:
            path = Path(member.name)
            if (
                member.isfile()
                and path.parent == Path("package/dist/providers/data")
                and path.suffix == ".json"
            ):
                with (
                    archive.extractfile(member) as source,
                    (target / path.name).open("xb") as dest,
                ):
                    shutil.copyfileobj(source, dest)
    if len(list(target.iterdir())) != 45:
        raise ValueError("incomplete catalog")


def export(repo, pin, prefix, target, *paths):
    # Do not include local configuration, untracked files or checkout changes.
    with tempfile.TemporaryFile() as tar:
        subprocess.run(
            [
                "git",
                "-C",
                str(repo),
                "archive",
                "--prefix=" + prefix + "/",
                pin,
                *paths,
            ],
            stdout=tar,
            check=True,
        )
        tar.seek(0)
        with tarfile.open(fileobj=tar) as source:
            source.extractall(target, filter="data")


def build(freehand, pi):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        deps = root / "deps"
        deps.mkdir()
        export(freehand, PINS["fh"], "freehand", deps, "src/freehand")
        export(pi, PINS["pi"], "pi", deps)
        package = json.loads((deps / "pi/packages/ai/package.json").read_text())
        if package["version"] != "1.9.1":
            raise ValueError("catalog version does not match Pi")
        (deps / ".dockerignore").write_text("pi/.npmrc\n")
        shutil.copyfile(HERE / "Dockerfile", deps / "Dockerfile")
        final = root / "catalog"
        final.mkdir()
        catalog(final / "data")
        shutil.copyfile(HERE / "catalog.Dockerfile", final / "Dockerfile")
        subprocess.run(
            ["docker", "build", "-t", "local/harness-fidelity:67a9683-7cf495d", "."],
            cwd=deps,
            check=True,
        )
        subprocess.run(
            ["docker", "build", "--network=none", "-t", IMAGE, "."],
            cwd=final,
            check=True,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("freehand", type=Path)
    parser.add_argument("pi", type=Path)
    args = parser.parse_args()
    build(args.freehand, args.pi)
