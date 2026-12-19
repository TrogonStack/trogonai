"""Open the retained journal of a signed integration test without an operator or writers."""

import argparse
import json
import os
import signal
import tempfile
import time
from pathlib import Path

import dashboard


def observe(root, port):
    if (not 1024 <= port <= 65535 or root.is_symlink() or not root.is_dir()
            or root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o077
            or any(p.is_symlink() for p in root.iterdir())):
        raise SystemExit("Expected a private integration directory and unprivileged port")
    manifest = json.loads((root / "journal.json").read_bytes())
    if (manifest["project"] != "signed-test" or not (root / "data/jetstream").is_dir()
            or not (root / "target/scheduler").is_dir()):
        raise SystemExit("Expected a retained signed integration test")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("NATS_", "SSH_"))}
    with tempfile.TemporaryDirectory(dir=root) as ports, dashboard.child(
        ["nats-server", "-js", "-a", "127.0.0.1", "-p", "-1", "-sd", root / "data",
         "--ports_file_dir", ports], env
    ) as broker:
        env.update(NATS_URL=dashboard.broker_url(broker, Path(ports)), NATS_TLS_DISABLED="true")
        command = [dashboard.CLI, "--project", "signed-test", "--incarnation", manifest["incarnation"],
                   "dashboard", "--port", str(port), "--test-archive", root / "target"]
        for provider in ("wasmcloud", "kubernetes"):
            path = root / f"reports/{provider}.json"
            if path.is_file():
                command.extend(["--report-archive", path])
        with dashboard.child(command, env) as reader:
            print(f"Read-only signed integration test at http://127.0.0.1:{port}/", flush=True)
            while reader.poll() is None and broker.poll() is None:
                time.sleep(1)
            raise SystemExit("The test journal or dashboard stopped")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--port", type=int, default=9152)
    args = parser.parse_args()
    os.umask(0o077)
    signal.signal(signal.SIGTERM, dashboard.stop)
    try:
        observe(args.archive.absolute(), args.port)
    except KeyboardInterrupt:
        pass
