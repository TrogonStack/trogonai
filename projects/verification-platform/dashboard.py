"""Run one persistent, local Scheduler rehearsal. No shared NATS settings are used."""

import argparse
import contextlib
import fcntl
import json
import os
import re
import signal
import subprocess
import tempfile
import time
from pathlib import Path
from urllib.parse import urlsplit

import diagnostics
import rehearsal

ROOT = diagnostics.catalog.ROOT
STATE = ROOT / ".trogonai/verification"
PROJECT = "rehearsal-scheduler"
CLI = ROOT / "rsworkspace/target/debug/trogon-verification"
COMPONENT = ROOT / "rsworkspace/dist/decider/schedules.wasm"


def receipts(directory):
    """Choose current producer receipts once. Never silently change a resumed release."""
    names = {"scheduler-journal": "design", "scheduler-proof": "source"}
    found = {}
    for row in diagnostics.report(directory)["producers"]:
        if row["producer"] in names and row["status"] == "current":
            found[names[row["producer"]]] = row["receipt"]
    missing = sorted(name for name, key in names.items() if key not in found)
    if missing:
        raise SystemExit("Collect current evidence first: " + ", ".join(missing))
    return found


@contextlib.contextmanager
def child(argv, env):
    proc = subprocess.Popen(argv, env=env, start_new_session=True)
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def broker_url(proc, directory):
    deadline = time.monotonic() + 10
    while proc.poll() is None and time.monotonic() < deadline:
        for path in directory.glob(f"*_{proc.pid}.ports"):
            try:
                url = json.loads(path.read_bytes())["nats"][0]
            except (ValueError, IndexError, KeyError):
                continue
            parsed = urlsplit(url)
            if (
                parsed.scheme == "nats"
                and parsed.hostname == "127.0.0.1"
                and parsed.port
            ):
                return f"nats://127.0.0.1:{parsed.port}"
            raise SystemExit("Expected a private loopback broker")
        time.sleep(0.05)
    raise SystemExit("Local JetStream did not start")


def launch(args, session):
    packets = (
        session / "products"
        if args.atlas or (session / "products").exists()
        else STATE / "products" / PROJECT
    )
    adapters = rehearsal.Adapters(args, session, PROJECT, packets)
    if not (packets / "atlas.json").is_file():
        raise SystemExit(
            "Pass --atlas with a built checkout or run the design adapter first."
        )
    manifest = session / "journal.json"
    store = session / "data"
    target = session / "target"
    if manifest.is_file():
        config = json.loads(manifest.read_bytes())
        if not store.is_dir() or not target.is_dir():
            raise SystemExit(
                "Original journal or target missing. Restore the session before continuing."
            )
    else:
        if store.exists() or target.exists():
            raise SystemExit("Missing journal pin. Restore it or use a new session.")
        config = receipts(STATE / "evidence")
        store.mkdir()
        target.mkdir()

    env = {k: v for k, v in os.environ.items() if not k.startswith("NATS_")}
    verify = [str(CLI), "--project", PROJECT]
    with tempfile.TemporaryDirectory(dir=session) as ports:
        nats = [
            "nats-server",
            "-js",
            "-a",
            "127.0.0.1",
            "-p",
            "-1",
            "-sd",
            str(store),
            "--ports_file_dir",
            ports,
        ]
        with child(nats, env) as broker:
            env.update(
                NATS_URL=broker_url(broker, Path(ports)), NATS_TLS_DISABLED="true"
            )
            if not manifest.exists():
                init = subprocess.check_output([*verify, "init"], env=env, timeout=30)
                config["incarnation"] = json.loads(init)["incarnation"]
                with manifest.open("x") as handle:
                    json.dump(config, handle)
            verify.extend(
                [
                    "--incarnation",
                    config["incarnation"],
                    "dashboard",
                    "--port",
                    str(args.port),
                ]
            )
            for report in args.report_archive:
                verify.extend(["--report-archive", str(report)])
            verify.extend(
                [
                    "operate",
                    "--rehearsal",
                    "--reviewer",
                    "observer",
                    "--root",
                    str(target),
                    "--component",
                    str(COMPONENT),
                    "--products",
                    str(packets),
                    "--evidence",
                    str(STATE / "evidence"),
                    "--design",
                    config["design"],
                    "--source",
                    config["source"],
                ]
            )
            with child(verify, env) as dashboard:
                print(f"Local rehearsal at http://127.0.0.1:{args.port}/", flush=True)
                while dashboard.poll() is None:
                    if broker.poll() is not None:
                        raise SystemExit("Local JetStream stopped")
                    adapters.reconcile(config["incarnation"])
                    time.sleep(1)
                raise SystemExit(dashboard.returncode)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--session", default="scheduler")
    parser.add_argument(
        "--atlas",
        type=Path,
        help="Export a local Atlas model and run Board and Harness after design approval",
    )
    parser.add_argument(
        "--providers",
        action="store_true",
        help="Run disposable wasmCloud and kind reports after routing",
    )
    parser.add_argument("--port", type=int, default=9148)
    parser.add_argument("--report-archive", action="append", type=Path, default=[])
    args = parser.parse_args()
    if (
        not re.fullmatch("[a-z][a-z0-9-]{0,47}", args.session)
        or not 1024 <= args.port <= 65535
    ):
        parser.error("Use a short lowercase session name and an unprivileged port.")
    if not CLI.is_file() or not COMPONENT.is_file():
        parser.error("Build the verification CLI and Scheduler component first.")
    os.umask(0o077)
    session = STATE / "dashboard" / args.session
    session.mkdir(parents=True, exist_ok=True)
    if (
        session.is_symlink()
        or session.stat().st_uid != os.getuid()
        or session.stat().st_mode & 0o077
    ):
        parser.error("Use a private local session directory.")
    if any(path.is_symlink() for path in session.iterdir()):
        parser.error("Unexpected link in session directory.")
    with (session / "lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            parser.error("This session is already open.")
        launch(args, session)


def stop(*_):
    raise KeyboardInterrupt


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, stop)
    try:
        main()
    except KeyboardInterrupt:
        pass
