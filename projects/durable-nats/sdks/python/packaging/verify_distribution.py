#!/usr/bin/env python3
"""Build, install, and qualify the durable-nats Python distribution."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import signal
import socket
import subprocess
import tarfile
import time
import tomllib
import zipfile
from dataclasses import dataclass, field
from datetime import datetime, timezone
from email.parser import Parser
from pathlib import Path, PurePosixPath
from typing import Any


DISTRIBUTION = "durable-nats-sdk"
PACKAGE = "durable_nats_sdk"
DEFAULT_RUNTIMES = ("3.11", "3.12", "3.13")
TAG_PREFIX = "durable-nats-sdk-v"


@dataclass
class Check:
    name: str
    status: str
    detail: str = ""


@dataclass
class Verification:
    mode: str
    release_tag: str | None
    source: dict[str, Any]
    artifacts: list[dict[str, Any]] = field(default_factory=list)
    checks: list[Check] = field(default_factory=list)
    runtimes: list[dict[str, Any]] = field(default_factory=list)
    toolchain: dict[str, Any] = field(default_factory=dict)
    engine: dict[str, Any] = field(default_factory=dict)
    api: dict[str, Any] = field(default_factory=dict)
    verification_source: dict[str, Any] | None = None
    reused_artifacts: bool = False
    publication: dict[str, str] = field(
        default_factory=lambda: {
            "status": "not-performed",
            "reason": "This verifier never uploads or signs artifacts.",
        }
    )

    def add(self, name: str, status: str, detail: str = "") -> None:
        self.checks.append(Check(name=name, status=status, detail=detail))

    @property
    def skipped(self) -> int:
        return sum(check.status == "skip" for check in self.checks)

    @property
    def failed(self) -> int:
        return sum(check.status == "fail" for check in self.checks)

    @property
    def passed(self) -> int:
        return sum(check.status == "pass" for check in self.checks)


def _file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _run(
    command: list[str],
    *,
    cwd: Path,
    log_path: Path,
    timeout: int = 300,
) -> subprocess.CompletedProcess[str]:
    completed = subprocess.run(
        command,
        cwd=cwd,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=timeout,
        check=False,
    )
    log_path.write_text(completed.stdout)
    if completed.returncode != 0:
        raise RuntimeError(
            f"command exited {completed.returncode}: {' '.join(command)}\n"
            f"see {log_path.name}"
        )
    return completed


def _git(repo_root: Path, *args: str) -> str:
    return subprocess.check_output(
        ["git", "-C", str(repo_root), *args], text=True
    ).strip()


def _source_snapshot(repo_root: Path, excluded_root: Path) -> dict[str, Any]:
    changed = _git(repo_root, "status", "--porcelain=v1", "--untracked-files=all")
    paths = _git(
        repo_root, "ls-files", "-z", "--cached", "--others", "--exclude-standard"
    ).split("\0")
    digest = hashlib.sha256()
    for raw_path in sorted(path for path in paths if path):
        path = repo_root / raw_path
        if path.is_relative_to(excluded_root):
            continue
        digest.update(raw_path.encode())
        digest.update(b"\0")
        if path.is_symlink():
            digest.update(b"symlink\0")
            digest.update(os.readlink(path).encode())
        elif path.is_file():
            digest.update(b"file\0")
            digest.update(path.read_bytes())
        digest.update(b"\0")

    return {
        "vcs": "git",
        "commit": _git(repo_root, "rev-parse", "HEAD"),
        "dirty": bool(changed),
        "changed_files": changed.splitlines(),
        "tree_sha256": digest.hexdigest(),
        "exact_tags": _git(repo_root, "tag", "--points-at", "HEAD").splitlines(),
    }


def _wheel_package_bytes(path: Path) -> dict[str, bytes]:
    with zipfile.ZipFile(path) as archive:
        return {
            PurePosixPath(name).relative_to(PACKAGE).as_posix(): archive.read(name)
            for name in archive.namelist()
            if name.startswith(f"{PACKAGE}/") and not name.endswith("/")
        }


def _sdist_package_bytes(path: Path) -> dict[str, bytes]:
    package_files: dict[str, bytes] = {}
    with tarfile.open(path, "r:gz") as archive:
        for member in archive.getmembers():
            if not member.isfile():
                continue
            marker = f"/src/{PACKAGE}/"
            prefix = f"src/{PACKAGE}/"
            if marker in member.name:
                relative = member.name.split(marker, 1)[1]
            elif member.name.startswith(prefix):
                relative = member.name[len(prefix) :]
            else:
                continue
            extracted = archive.extractfile(member)
            if extracted is not None:
                package_files[relative] = extracted.read()
    return package_files


def _installed_package_bytes(package_root: Path) -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    for path in sorted(package_root.rglob("*")):
        if not path.is_file() or "__pycache__" in path.parts or path.suffix == ".pyc":
            continue
        files[path.relative_to(package_root).as_posix()] = path.read_bytes()
    return files


def _compare_bytes(
    expected: dict[str, bytes], installed: dict[str, bytes]
) -> tuple[bool, str]:
    missing = sorted(set(expected) - set(installed))
    extra = sorted(set(installed) - set(expected))
    changed = sorted(
        name for name in set(expected) & set(installed) if expected[name] != installed[name]
    )
    if missing or extra or changed:
        return False, f"missing={missing}, extra={extra}, changed={changed}"
    return True, f"{len(expected)} files match"


def _wheel_metadata(path: Path) -> dict[str, str]:
    with zipfile.ZipFile(path) as archive:
        metadata_name = next(
            name for name in archive.namelist() if name.endswith(".dist-info/METADATA")
        )
        parsed = Parser().parsestr(archive.read(metadata_name).decode())
    return {
        "name": parsed.get("Name", ""),
        "version": parsed.get("Version", ""),
        "requires_python": parsed.get("Requires-Python", ""),
    }


def _parse_json_output(output: str) -> Any:
    decoder = json.JSONDecoder()
    for match in re.finditer(r"^\{", output, re.MULTILINE):
        try:
            value, _ = decoder.raw_decode(output[match.start() :])
        except json.JSONDecodeError:
            continue
        return value
    raise ValueError("command output did not contain a JSON object")


def _venv_python(venv_root: Path) -> Path:
    if os.name == "nt":
        return venv_root / "Scripts" / "python.exe"
    return venv_root / "bin" / "python"


def _install_consumer(
    *,
    artifact: Path,
    artifact_kind: str,
    runtime: str,
    work_root: Path,
    smoke_source: Path,
    log_dir: Path,
) -> tuple[Path, Path, dict[str, Any]]:
    consumer_root = work_root / f"consumer-{artifact_kind}-py{runtime}"
    consumer_root.mkdir(parents=True)
    venv_root = consumer_root / ".venv"
    _run(
        ["uv", "venv", "--python", runtime, str(venv_root)],
        cwd=consumer_root,
        log_path=log_dir / f"{artifact_kind}-py{runtime}-venv.log",
    )
    python = _venv_python(venv_root)
    _run(
        ["uv", "pip", "install", "--python", str(python), str(artifact)],
        cwd=consumer_root,
        log_path=log_dir / f"{artifact_kind}-py{runtime}-install.log",
        timeout=600,
    )
    smoke_copy = consumer_root / smoke_source.name
    shutil.copy2(smoke_source, smoke_copy)
    output = consumer_root / "consumer-receipt.json"
    _run(
        [
            str(python),
            "-I",
            str(smoke_copy),
            "--mode",
            "local-replay",
            "--expected-install-root",
            str(venv_root),
            "--output",
            str(output),
        ],
        cwd=consumer_root,
        log_path=log_dir / f"{artifact_kind}-py{runtime}-smoke.log",
    )
    return venv_root, python, json.loads(output.read_text())


def _verify_installed_bytes(
    *,
    artifact_bytes: dict[str, bytes],
    consumer_receipt: dict[str, Any],
    venv_root: Path,
    verification: Verification,
    check_name: str,
) -> None:
    relative_root = Path(consumer_receipt["distribution"]["package_root"])
    package_root = (venv_root / relative_root).resolve()
    package_root.relative_to(venv_root.resolve())
    matches, detail = _compare_bytes(
        artifact_bytes, _installed_package_bytes(package_root)
    )
    verification.add(check_name, "pass" if matches else "fail", detail)
    if not matches:
        raise RuntimeError(f"{check_name}: {detail}")


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _find_nats_server() -> Path | None:
    found = shutil.which("nats-server")
    if found is None:
        return None
    found_path = Path(found).resolve()
    if "mise" not in found_path.parts or "shims" not in found_path.parts:
        return found_path

    path_entries = []
    for entry in os.environ.get("PATH", "").split(os.pathsep):
        entry_path = Path(entry)
        if "mise" in entry_path.parts and "shims" in entry_path.parts:
            continue
        path_entries.append(entry)
    direct = shutil.which("nats-server", path=os.pathsep.join(path_entries))
    return Path(direct).resolve() if direct else found_path


def _wait_for_tcp(
    host: str,
    port: int,
    process: subprocess.Popen[str],
    timeout: float = 15.0,
) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"process exited before opening {host}:{port}")
        try:
            with socket.create_connection((host, port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.1)
    raise TimeoutError(f"timed out waiting for {host}:{port}")


def _stop_process(process: subprocess.Popen[str] | None) -> None:
    if process is None or process.poll() is not None:
        return
    try:
        os.killpg(os.getpgid(process.pid), signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        return
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(os.getpgid(process.pid), signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        process.wait()


def _qualify_engine(
    *,
    engine_binary: Path,
    nats_server: Path,
    consumer_python: Path,
    consumer_root: Path,
    smoke_source: Path,
    work_root: Path,
    log_dir: Path,
) -> dict[str, Any]:
    nats_port = _free_port()
    http_port = _free_port()
    nats_url = f"nats://127.0.0.1:{nats_port}"
    http_url = f"http://127.0.0.1:{http_port}"
    nats_log_path = log_dir / "engine-nats.log"
    engine_log_path = log_dir / "engine-server.log"
    nats_process: subprocess.Popen[str] | None = None
    engine_process: subprocess.Popen[str] | None = None
    work_root.mkdir(parents=True, exist_ok=True)

    with nats_log_path.open("w") as nats_log, engine_log_path.open("w") as engine_log:
        try:
            nats_process = subprocess.Popen(
                [
                    str(nats_server),
                    "-js",
                    "-a",
                    "127.0.0.1",
                    "-p",
                    str(nats_port),
                    "-sd",
                    str(work_root / "jetstream"),
                ],
                cwd=work_root,
                stdout=nats_log,
                stderr=subprocess.STDOUT,
                text=True,
                start_new_session=True,
            )
            _wait_for_tcp("127.0.0.1", nats_port, nats_process)
            engine_process = subprocess.Popen(
                [
                    str(engine_binary),
                    "connect-serve",
                    "--nats-url",
                    nats_url,
                    "--http-addr",
                    f"127.0.0.1:{http_port}",
                    "--partitions",
                    "1",
                ],
                cwd=work_root,
                stdout=engine_log,
                stderr=subprocess.STDOUT,
                text=True,
                start_new_session=True,
            )
            _wait_for_tcp("127.0.0.1", http_port, engine_process)

            smoke_copy = consumer_root / smoke_source.name
            if not smoke_copy.exists():
                shutil.copy2(smoke_source, smoke_copy)
            output = consumer_root / "engine-consumer-receipt.json"
            _run(
                [
                    str(consumer_python),
                    "-I",
                    str(smoke_copy),
                    "--mode",
                    "engine",
                    "--expected-install-root",
                    str(consumer_root / ".venv"),
                    "--output",
                    str(output),
                    "--nats-url",
                    nats_url,
                    "--http-url",
                    http_url,
                ],
                cwd=consumer_root,
                log_path=log_dir / "engine-consumer-smoke.log",
                timeout=60,
            )
            consumer_receipt = json.loads(output.read_text())
            promise_id = consumer_receipt["result"]["promise_id"]
            cli_result = _run(
                [
                    str(engine_binary),
                    "promises",
                    "get",
                    promise_id,
                    "--nats-url",
                    nats_url,
                    "--origin",
                    "distribution-smoke",
                ],
                cwd=work_root,
                log_path=log_dir / "engine-cli-read.log",
                timeout=60,
            )
            cli_payload = _parse_json_output(cli_result.stdout)
            promise = cli_payload["data"]["promise"]
            if promise["id"] != promise_id or promise["state"] != "resolved":
                raise AssertionError(f"unexpected CLI promise: {promise}")

            return {
                "status": "pass",
                "promise_id": promise_id,
                "consumer_result": consumer_receipt["result"]["result"],
                "cli_state": promise["state"],
                "wire_version": consumer_receipt["wire_version"],
                "checks": consumer_receipt["checks"],
            }
        finally:
            _stop_process(engine_process)
            _stop_process(nats_process)


def _write_receipts(
    *,
    output_dir: Path,
    verification: Verification,
    invocation: list[str],
) -> None:
    summary = {
        "passed": verification.passed,
        "skipped": verification.skipped,
        "failed": verification.failed,
    }
    payload = {
        "schema_version": 1,
        "distribution": DISTRIBUTION,
        "mode": verification.mode,
        "release_tag": verification.release_tag,
        "invocation": invocation,
        "source": verification.source,
        "verification_source": verification.verification_source,
        "reused_artifacts": verification.reused_artifacts,
        "toolchain": verification.toolchain,
        "api": verification.api,
        "artifacts": verification.artifacts,
        "runtimes": verification.runtimes,
        "engine": verification.engine,
        "checks": [check.__dict__ for check in verification.checks],
        "summary": summary,
        "publication": verification.publication,
    }
    (output_dir / "receipt.json").write_text(
        json.dumps(payload, indent=2, sort_keys=True) + "\n"
    )
    checksum_lines = [
        f"{artifact['sha256']}  dist/{artifact['filename']}"
        for artifact in verification.artifacts
    ]
    (output_dir / "SHA256SUMS").write_text("\n".join(checksum_lines) + "\n")

    title = (
        "Tagged release verification"
        if verification.mode == "tagged-release"
        else "Untagged rehearsal, not a release"
    )
    lines = [
        f"# {title}",
        "",
        f"- Distribution: `{DISTRIBUTION}`",
        f"- Mode: `{verification.mode}`",
        f"- Release tag: `{verification.release_tag or 'none'}`",
        f"- Source commit: `{verification.source.get('commit', 'unknown')}`",
        f"- Source tree SHA-256: `{verification.source.get('tree_sha256', 'unknown')}`",
        f"- Verification source tree SHA-256: `{(verification.verification_source or verification.source).get('tree_sha256', 'unknown')}`",
        f"- Source dirty: `{str(verification.source.get('dirty', True)).lower()}`",
        f"- Reused artifacts without rebuilding: `{str(verification.reused_artifacts).lower()}`",
        f"- Wire API version: `{verification.api.get('python', 'unknown')}`",
        f"- Engine protocol version: `{verification.api.get('engine', 'unknown')}`",
        f"- Checks: {summary['passed']} passed, {summary['skipped']} skipped, {summary['failed']} failed",
        f"- Publication: `{verification.publication['status']}`",
        "",
        "## Artifacts",
        "",
        "| Kind | File | Bytes | SHA-256 |",
        "| --- | --- | ---: | --- |",
    ]
    for artifact in verification.artifacts:
        lines.append(
            f"| {artifact['kind']} | `{artifact['filename']}` | "
            f"{artifact['size']} | `{artifact['sha256']}` |"
        )
    lines.extend(["", "## Checks", "", "| Check | Result | Detail |", "| --- | --- | --- |"])
    for check in verification.checks:
        detail = check.detail.replace("|", "\\|").replace("\n", " ")
        lines.append(f"| {check.name} | {check.status.upper()} | {detail} |")
    lines.extend(
        [
            "",
            "Skipped checks remain open qualification work. This receipt does not "
            "authorize publication.",
            "",
        ]
    )
    (output_dir / "receipt.md").write_text("\n".join(lines))


def _parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--output-dir",
        type=Path,
        help="Receipt and artifact directory. Defaults under target/.",
    )
    parser.add_argument(
        "--python",
        action="append",
        dest="runtimes",
        help="Runtime to verify. Repeat for a matrix. Defaults to 3.11, 3.12, 3.13.",
    )
    parser.add_argument("--build-python", default="3.12")
    parser.add_argument("--release-tag")
    parser.add_argument("--engine-binary", type=Path)
    parser.add_argument("--nats-server", type=Path)
    parser.add_argument(
        "--skip-engine",
        action="store_true",
        help="Record engine qualification as skipped for an untagged rehearsal.",
    )
    parser.add_argument(
        "--reuse-artifacts",
        action="store_true",
        help="Resume verification with the exact artifacts in --output-dir.",
    )
    return parser.parse_args()


def main() -> int:
    args = _parse_args()
    package_root = Path(__file__).resolve().parent.parent
    repo_root = package_root.parents[1]
    timestamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    short_head = _git(repo_root, "rev-parse", "--short", "HEAD")
    output_dir = (
        args.output_dir
        if args.output_dir is not None
        else repo_root / "target" / "python-distribution" / f"{timestamp}-{short_head}"
    ).resolve()
    if (
        not args.reuse_artifacts
        and (output_dir / "dist").exists()
        and any((output_dir / "dist").iterdir())
    ):
        raise SystemExit(f"refusing to mix artifacts in {output_dir / 'dist'}")
    output_dir.mkdir(parents=True, exist_ok=True)
    log_dir = output_dir / "logs"
    log_dir.mkdir(exist_ok=True)
    run_label = f"resume-{time.time_ns()}" if args.reuse_artifacts else ""
    work_root = output_dir / run_label if run_label else output_dir
    active_log_dir = log_dir / run_label if run_label else log_dir
    work_root.mkdir(parents=True, exist_ok=True)
    active_log_dir.mkdir(parents=True, exist_ok=True)

    current_source = _source_snapshot(repo_root, output_dir)
    existing_receipt: dict[str, Any] | None = None
    if args.reuse_artifacts:
        receipt_path = output_dir / "receipt.json"
        if not receipt_path.is_file():
            raise SystemExit("--reuse-artifacts requires an existing receipt.json")
        existing_receipt = json.loads(receipt_path.read_text())
        source = existing_receipt["source"]
        mode = existing_receipt["mode"]
        release_tag = existing_receipt.get("release_tag")
        if args.release_tag and args.release_tag != release_tag:
            raise SystemExit("the requested release tag differs from the receipt")
    else:
        source = current_source
        release_tag = args.release_tag
        mode = "tagged-release" if release_tag else "untagged-rehearsal"

    if mode == "tagged-release":
        if not release_tag or release_tag not in current_source["exact_tags"]:
            raise SystemExit("the requested release tag must point at HEAD")
        if current_source["dirty"] or source["dirty"]:
            raise SystemExit("a tagged release requires a clean source tree")
        if (source["commit"], source["tree_sha256"]) != (
            current_source["commit"], current_source["tree_sha256"]
        ):
            raise SystemExit("tagged artifacts must be verified from their original source")
        if set(args.runtimes or DEFAULT_RUNTIMES) != set(DEFAULT_RUNTIMES) or args.build_python != "3.12":
            raise SystemExit("tagged verification requires the full supported runtime matrix and Python 3.12 builder")
        if args.skip_engine:
            raise SystemExit("tagged release verification cannot skip engine qualification")

    verification = Verification(
        mode=mode,
        release_tag=release_tag,
        source=source,
        verification_source=current_source if args.reuse_artifacts else None,
        reused_artifacts=args.reuse_artifacts,
    )
    invocation = [
        part
        for runtime in (args.runtimes or DEFAULT_RUNTIMES)
        for part in ("--python", runtime)
    ]
    if release_tag:
        invocation.extend(["--release-tag", release_tag])
    if args.skip_engine:
        invocation.append("--skip-engine")
    if args.reuse_artifacts:
        invocation.append("--reuse-artifacts")

    try:
        with (package_root / "pyproject.toml").open("rb") as handle:
            project = tomllib.load(handle)["project"]
        expected_version = project["version"]
        if release_tag and release_tag != f"{TAG_PREFIX}{expected_version}":
            raise RuntimeError(
                f"tag {release_tag} does not match project version {expected_version}"
            )

        build_python_path = Path(
            subprocess.check_output(
                ["uv", "python", "find", args.build_python], text=True
            ).strip()
        )
        build_python_version = subprocess.check_output(
            [
                str(build_python_path),
                "-c",
                "import platform; print(platform.python_version())",
            ],
            text=True,
        ).strip()
        uv_version = subprocess.check_output(["uv", "--version"], text=True).strip()
        if not args.reuse_artifacts:
            verification.toolchain = {
                "uv": uv_version,
                "build_python": build_python_version,
                "platform": f"{platform.system()}-{platform.machine()}",
            }
        else:
            verification.toolchain = existing_receipt.get("toolchain", {})

        dist_dir = output_dir / "dist"
        dist_dir.mkdir(exist_ok=True)
        if args.reuse_artifacts:
            wheels = sorted(dist_dir.glob("*.whl"))
            sdists = sorted(dist_dir.glob("*.tar.gz"))
            if len(wheels) != 1 or len(sdists) != 1:
                raise RuntimeError(
                    f"expected one wheel and one sdist, found {len(wheels)} and {len(sdists)}"
                )
            wheel, sdist = wheels[0], sdists[0]
            recorded = {
                artifact["kind"]: artifact
                for artifact in existing_receipt.get("artifacts", [])
            }
            for kind, artifact in (("wheel", wheel), ("sdist", sdist)):
                actual = {
                    "kind": kind,
                    "filename": artifact.name,
                    "size": artifact.stat().st_size,
                    "sha256": _file_sha256(artifact),
                }
                if recorded.get(kind) != actual:
                    raise RuntimeError(f"reused {kind} differs from the receipt")
                verification.artifacts.append(actual)
            verification.add(
                "build-once",
                "pass",
                "reused exact wheel and sdist without invoking a build",
            )
        else:
            _run(
                [
                    "uv",
                    "build",
                    "--python",
                    str(build_python_path),
                    "--out-dir",
                    str(dist_dir),
                ],
                cwd=package_root,
                log_path=active_log_dir / "build.log",
                timeout=600,
            )
            wheels = sorted(dist_dir.glob("*.whl"))
            sdists = sorted(dist_dir.glob("*.tar.gz"))
            if len(wheels) != 1 or len(sdists) != 1:
                raise RuntimeError(
                    f"expected one wheel and one sdist, found {len(wheels)} and {len(sdists)}"
                )
            wheel, sdist = wheels[0], sdists[0]
            for kind, artifact in (("wheel", wheel), ("sdist", sdist)):
                verification.artifacts.append(
                    {
                        "kind": kind,
                        "filename": artifact.name,
                        "size": artifact.stat().st_size,
                        "sha256": _file_sha256(artifact),
                    }
                )
            verification.add("build-once", "pass", "one wheel and one sdist")

        metadata = _wheel_metadata(wheel)
        if metadata != {
            "name": DISTRIBUTION,
            "version": expected_version,
            "requires_python": project["requires-python"],
        }:
            raise RuntimeError(f"unexpected wheel metadata: {metadata}")
        verification.add("wheel-metadata", "pass", json.dumps(metadata, sort_keys=True))

        wheel_bytes = _wheel_package_bytes(wheel)
        sdist_bytes = _sdist_package_bytes(sdist)
        matches, detail = _compare_bytes(wheel_bytes, sdist_bytes)
        verification.add("wheel-sdist-package-bytes", "pass" if matches else "fail", detail)
        if not matches:
            raise RuntimeError(detail)

        smoke_source = package_root / "packaging" / "consumer_smoke.py"
        runtimes = args.runtimes or list(DEFAULT_RUNTIMES)
        wheel_consumers: dict[str, tuple[Path, Path]] = {}
        for runtime in runtimes:
            venv_root, consumer_python, consumer_receipt = _install_consumer(
                artifact=wheel,
                artifact_kind="wheel",
                runtime=runtime,
                work_root=work_root,
                smoke_source=smoke_source,
                log_dir=active_log_dir,
            )
            wheel_consumers[runtime] = (venv_root, consumer_python)
            verification.add(
                f"wheel-install-import-replay-py{runtime}",
                "pass",
                f"version {consumer_receipt['distribution']['version']}",
            )
            _verify_installed_bytes(
                artifact_bytes=wheel_bytes,
                consumer_receipt=consumer_receipt,
                venv_root=venv_root,
                verification=verification,
                check_name=f"wheel-installed-bytes-py{runtime}",
            )
            verification.runtimes.append(
                {
                    "python": runtime,
                    "artifact": "wheel",
                    "status": "pass",
                    "replay": consumer_receipt["result"],
                    "skipped": consumer_receipt["checks"]["skipped"],
                }
            )

        venv_root, _, consumer_receipt = _install_consumer(
            artifact=sdist,
            artifact_kind="sdist",
            runtime=args.build_python,
            work_root=work_root,
            smoke_source=smoke_source,
            log_dir=active_log_dir,
        )
        verification.add(
            f"sdist-install-import-replay-py{args.build_python}",
            "pass",
            f"version {consumer_receipt['distribution']['version']}",
        )
        _verify_installed_bytes(
            artifact_bytes=sdist_bytes,
            consumer_receipt=consumer_receipt,
            venv_root=venv_root,
            verification=verification,
            check_name=f"sdist-installed-bytes-py{args.build_python}",
        )
        verification.runtimes.append(
            {
                "python": args.build_python,
                "artifact": "sdist",
                "status": "pass",
                "replay": consumer_receipt["result"],
                "skipped": consumer_receipt["checks"]["skipped"],
            }
        )
        verification.api = {
            "python": consumer_receipt["wire_version"],
            "engine": "unknown",
            "match": None,
        }

        constants = (repo_root / "src" / "constants.rs").read_text()
        version_match = re.search(r'pub const VERSION: &str = "([^"]+)"', constants)
        if version_match is None:
            raise RuntimeError("could not read engine protocol version")
        verification.api["engine"] = version_match.group(1)
        verification.api["match"] = verification.api["python"] == verification.api["engine"]
        verification.add(
            "wire-api-version-match",
            "pass" if verification.api["match"] else "fail",
            f"python={verification.api['python']} engine={verification.api['engine']}",
        )
        if not verification.api["match"]:
            raise RuntimeError("Python and engine wire API versions differ")

        engine_binary = args.engine_binary.resolve() if args.engine_binary else None
        nats_server = (
            args.nats_server.resolve()
            if args.nats_server
            else _find_nats_server()
        )
        if args.skip_engine:
            verification.add("engine-qualification", "skip", "explicit --skip-engine")
        elif engine_binary is None or nats_server is None:
            detail = "requires --engine-binary and nats-server on PATH"
            if mode == "tagged-release":
                raise RuntimeError(f"tagged release verification: {detail}")
            verification.add("engine-qualification", "skip", detail)
        else:
            if not engine_binary.is_file():
                raise RuntimeError(f"engine binary not found: {engine_binary}")
            if not nats_server.is_file():
                raise RuntimeError(f"NATS server not found: {nats_server}")
            verification.toolchain["engine_sha256"] = _file_sha256(engine_binary)
            verification.toolchain["nats_server"] = subprocess.check_output(
                [str(nats_server), "--version"], text=True
            ).strip()
            engine_runtime = (
                args.build_python
                if args.build_python in wheel_consumers
                else runtimes[0]
            )
            _, engine_python = wheel_consumers[engine_runtime]
            engine_consumer_root = work_root / f"consumer-wheel-py{engine_runtime}"
            verification.engine = _qualify_engine(
                engine_binary=engine_binary,
                nats_server=nats_server,
                consumer_python=engine_python,
                consumer_root=engine_consumer_root,
                smoke_source=smoke_source,
                work_root=work_root / "engine-work",
                log_dir=active_log_dir,
            )
            verification.engine["consumer_python"] = engine_runtime
            verification.engine["wheel_sha256"] = next(
                artifact["sha256"]
                for artifact in verification.artifacts
                if artifact["kind"] == "wheel"
            )
            verification.add(
                "engine-qualification",
                "pass",
                f"python={engine_runtime} wheel={verification.engine['wheel_sha256'][:12]}",
            )
    except Exception as error:
        verification.add("verification", "fail", str(error))
    finally:
        receipt_dir = work_root if args.reuse_artifacts and verification.failed else output_dir
        _write_receipts(
            output_dir=receipt_dir,
            verification=verification,
            invocation=invocation,
        )

    print(
        f"{mode}: {verification.passed} passed, {verification.skipped} skipped, "
        f"{verification.failed} failed"
    )
    print(f"Receipt: {receipt_dir / 'receipt.md'}")
    return 1 if verification.failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
