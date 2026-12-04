import json
import os
from pathlib import Path
import subprocess
import time


def report(kind, **fields):
    print(json.dumps({"kind": kind, **fields}), flush=True)


def directory(raw):
    if not raw or len(raw) > 4096 or "\n" in raw or "\r" in raw:
        return None
    path = Path(raw)
    if not path.is_absolute():
        return None
    path = path.resolve()
    if len(path.parts) < 3 or path == Path.home().resolve():
        return None
    return path


def beneath(raw, parent):
    path = directory(raw)
    return path if path and parent and path != parent and path.is_relative_to(parent) else None


def probe(command, deadline):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return "budget_exhausted", ""
    try:
        result = subprocess.run(
            command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            encoding="utf-8", errors="replace", timeout=min(5, remaining), check=False,
        )
    except subprocess.TimeoutExpired:
        return "timeout", ""
    except OSError:
        return "unavailable", ""
    return ("ok" if result.returncode == 0 else f"exit_{result.returncode}"), result.stdout[:8192]


def path_details(label, path):
    if path is None:
        report("path", label=label, status="unavailable")
    else:
        report(
            "path", label=label, path=str(path), symlink=path.is_symlink(),
            realpath=str(path.resolve()), exists=path.exists(),
        )


def disk_usage(label, path, deadline):
    if path is None:
        report("du", label=label, status="outside_scope")
        return
    if not path.exists():
        report("du", label=label, path=str(path), status="missing")
        return
    status, output = probe(["du", "-sx", "-B1", "--", str(path)], deadline)
    fields = {"label": label, "path": str(path), "status": status}
    if status == "ok":
        first = output.split(maxsplit=1)
        if first and first[0].isdigit():
            fields["bytes"] = int(first[0])
        else:
            fields["status"] = "invalid_output"
    report("du", **fields)


def main():
    deadline = time.monotonic() + 30
    root = directory(os.environ.get("GITHUB_WORKSPACE"))
    temporary = directory(os.environ.get("RUNNER_TEMP"))
    output_root = directory(os.environ.get("BAZEL_OUTPUT_USER_ROOT"))
    if root is None:
        report("snapshot", status="invalid_workspace")
        return
    paths = ["/", "/mnt"]
    if temporary:
        paths.append(str(temporary))
    for label, options in [("df_bytes", ["-B1"]), ("df_inodes", ["-i"])]:
        status, output = probe(["df", *options, "--", *paths], deadline)
        report(label, status=status, lines=output.splitlines()[:16])

    status, output = probe(
        ["bazel", "--noblock_for_lock", "info", "output_base", "bazel-testlogs"], deadline,
    )
    info = {}
    for line in output.splitlines()[:16]:
        key, separator, value = line.partition(": ")
        if separator and key in {"output_base", "bazel-testlogs"}:
            info[key] = value
    base = beneath(info.get("output_base"), output_root) if status == "ok" else None
    logs = beneath(info.get("bazel-testlogs"), base) if base else None
    report("bazel_info", status=status, scoped_output_base=str(base) if base else None)
    path_details("workspace_testlogs", root / "bazel-testlogs")
    path_details("canonical_testlogs", logs)

    disk_usage("repository", root, deadline)
    disk_usage("bazel_output_base", base, deadline)
    for name in ["bazel-disk-cache", "bazel-repository-cache"]:
        cache = beneath(str(temporary / name), temporary) if temporary else None
        disk_usage(name, cache, deadline)
    docker = beneath("/mnt/docker", Path("/mnt"))
    disk_usage("docker", docker, deadline)


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        report("snapshot", status="unavailable", reason=type(error).__name__)
