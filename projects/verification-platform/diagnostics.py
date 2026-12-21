"""Explain the newest local receipt for each producer without executing any proof."""

import argparse
import json
import os
import re
import shutil
import socket
import sys
import tomllib
from pathlib import Path

import catalog
import evidence as ev

STORE = catalog.ROOT / ".trogonai/verification/evidence"
HEX = re.compile(r"[0-9a-f]{64}")
VERSION = r"(\d{1,4}\.\d{1,3}\.\d{1,4}(?:-rc\d{1,2}|-nightly)?)\b"
VERSION_FORMATS = {
    "lean": r"Lean \(version ",
    "rustc": r"rustc ",
    "cargo": r"cargo ",
    "everystate": r"everystate ",
    "docker": r"Docker version ",
    "mise": r"(?:mise )?",
    "charon": r"(?:(?:Charon|charon) (?:version )?)?",
}
JOURNAL = {
    "journal-lean": ("lean-model", "mise and the pinned Lean toolchain."),
    "journal-tlc": (
        "tlc-model",
        "mise, Docker and the TLC jar pinned by the launcher.",
    ),
}
RECEIPT_PREFIX = b'{"artifacts":'
MAX_OBJECTS = 4096
MAX_PACKET = 256 * 1024
MAX_SCAN = 32 * 1024 * 1024
MAX_PATHS = 512
MAX_LABELS = 128
MAX_JSON = 1024 * 1024 - 1
INVALID = (
    ValueError,
    KeyError,
    TypeError,
    AttributeError,
    OSError,
    RecursionError,
    IndexError,
)


def safe_path(value):
    return (
        isinstance(value, str)
        and len(value) <= 240
        and re.fullmatch(r"[a-zA-Z0-9_./-]+", value)
        and not {"", ".", ".."}.intersection(value.split("/"))
    )


def newest(store):
    """A bad newest receipt must never cause a silent fallback to an older green one."""
    found = {}
    budget = MAX_SCAN
    if store.is_symlink():
        return {}, True
    if not store.exists():
        return found, False
    if not store.is_dir():
        return {}, True
    try:
        for index, path in enumerate(store.iterdir()):
            if index >= MAX_OBJECTS:
                return {}, True
            if not HEX.fullmatch(path.name):
                continue
            if path.is_symlink() or not path.is_file():
                return {}, True
            metadata = path.stat()
            if metadata.st_size > MAX_PACKET:
                with path.open("rb") as file:
                    if file.read(len(RECEIPT_PREFIX)) == RECEIPT_PREFIX:
                        return {}, True
                continue
            budget -= metadata.st_size
            if budget < 0:
                return {}, True
            raw = ev.artifact(path)
            # A short output can be complete, even when empty. A partial receipt
            # is named for the full packet, so its bytes won't match the digest.
            if RECEIPT_PREFIX.startswith(raw) and ev.digest(raw) != path.name:
                return {}, True
            if not raw.lstrip().startswith(b"{"):
                continue
            try:
                packet = json.loads(raw, object_pairs_hook=catalog.unique_fields)
            except INVALID:
                if raw.startswith(RECEIPT_PREFIX):
                    return {}, True
                continue
            name = packet.get("producer") if isinstance(packet, dict) else None
            if not isinstance(name, str):
                continue
            stamp = (metadata.st_mtime_ns, path.name)
            if stamp > found.get(name, ()):
                found[name] = stamp
    except OSError:
        return {}, True
    return found, False


def version(tool, text):
    if isinstance(text, str):
        match = re.search(
            "^" + VERSION_FORMATS[tool] + VERSION, text[:2048], re.MULTILINE
        )
        if match:
            return match[1]
    return None


def pins(*, methods: set[str] | None = None):
    """Read just the selected repository pins, or the full inventory for diagnostics."""
    root = catalog.ROOT
    selected = {}
    if methods is None or "lean" in methods:
        _, selected["lean"] = ev.TOOLCHAIN.rsplit("@", 1)
    if methods is None or "tlc" in methods:
        tlc = (root / ".config/mise/tasks/tla/check").read_text()
        selected["tlc"] = ev.single(r"^readonly TLA_TOOLS_VERSION=([0-9.]+)$", tlc)
    if methods is None or "hydro" in methods:
        hydro = tomllib.loads(
            (root / "projects/hydro-verification/.config/mise/config.toml").read_text()
        )
        selected["hydro-rust"] = hydro["tools"]["rust"]["version"]
    if methods is not None:
        return selected

    source = json.loads((root / "projects/scheduler-proof/toolchain.json").read_text())
    tools = tomllib.loads((root / ".config/mise/config.toml").read_text())["tools"]
    return {
        **selected,
        "rustc": tools["rust"]["version"],
        "cargo": tools["rust"]["version"],
        "everystate": tools["github:mattzcarey/everystate"]["version"],
        "proof-rust": source["rust_toolchain"],
        "charon": source["charon_revision"],
    }


def required(program):
    tools = ["mise"]
    if program.method in ev.owner.MODELS or program.method == "tlc":
        tools.extend(["docker", "docker-engine", "tlc"])
    if program.method in ev.owner.MODELS:
        tools.extend(["rustc", "cargo"])
    if program.method == ev.owner.STORE:
        tools.append("everystate")
    if program.method in ev.owner.SOURCES:
        tools.extend(["charon", "proof-rust"])
    if program.method not in {"hydro", "tlc"}:
        tools.append("lean")
    if program.method == "hydro":
        tools.append("hydro-rust")
    return tools


def query(*argv):
    env = dict(
        os.environ, MISE_OFFLINE="1", MISE_AUTO_INSTALL="0", RUSTUP_AUTO_INSTALL="0"
    )
    return ev.run_bounded(argv, 3, env).decode().strip()


def engine():
    endpoint = (
        os.environ.get("DOCKER_HOST") if not os.environ.get("DOCKER_CONTEXT") else None
    )
    if not endpoint:
        endpoint = query(
            "docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"
        )
    if not endpoint.startswith("unix:///"):
        return "remote-skipped"
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(2)
        connection.connect(endpoint.removeprefix("unix://"))
        connection.sendall(b"GET /_ping HTTP/1.0\r\nHost: localhost\r\n\r\n")
        if connection.recv(256).startswith((b"HTTP/1.0 200 ", b"HTTP/1.1 200 ")):
            return "available"
        return "unavailable"


def probe(tool, pin):
    result = {"tool": tool, "required": pin, "status": "unverified", "version": None}
    try:
        if tool == "docker-engine":
            return dict(result, status=engine())
        if tool == "tlc":
            cache = Path(os.getenv("XDG_CACHE_HOME", Path.home() / ".cache"))
            jar = cache / "trogonai/tla" / pin / "tla2tools.jar"
            if not jar.is_file():
                return dict(result, status="uncached")
            script = (catalog.ROOT / ".config/mise/tasks/tla/check").read_text()
            expected = ev.single(r"^readonly TLA_TOOLS_SHA256=([0-9a-f]{64})$", script)
            if ev.digest(ev.artifact(jar)) == expected:
                return dict(result, status="matched", version=pin)
            return dict(result, status="mismatch")
        binary = shutil.which(tool)
        selector = tool
        if tool == "charon":
            folder = Path(
                os.environ.get(
                    "AENEAS_DIR",
                    catalog.ROOT / "projects/scheduler-proof/.tools/aeneas",
                )
            )
            try:
                folder = folder.expanduser()
            except RuntimeError:
                return result
            binary = shutil.which(str(folder / "charon"))
        elif tool == "lean":
            binary = query("mise", "which", "lean", "--tool", ev.TOOLCHAIN)
        elif tool in {"hydro-rust", "proof-rust"}:
            selector = "rustc"
            binary = query("rustup", "which", "rustc", "--toolchain", pin)
        if not binary or not Path(binary).is_file():
            return dict(result, status="missing")
        raw = query(binary, "version" if tool == "charon" else "--version")
        observed = version(selector, raw)
        if observed:
            status = "observed"
            if tool == "charon":
                status = "matched" if f"({pin})" in raw else "mismatch"
            elif pin and tool != "proof-rust":
                status = "matched" if pin == observed else "mismatch"
            return dict(result, status=status, version=observed)
    except (OSError, ValueError):
        if tool == "docker-engine":
            result["status"] = "unavailable"
    return result


def versions(store, packet):
    name = packet["producer"]
    if name in ev.owner.SOURCES:
        data = ev.get(store, packet["artifacts"]["result.json"])
        tools = ev.owner.decoded(data)["inputs"]
        fields = {"lean": tools.get("lean"), "rustc": tools.get("rustc")}
    elif name == ev.owner.STORE:
        tools = packet["observation"]["trace_conformance"]["tools"]
        fields = {
            "lean": tools["lean"],
            "everystate": tools["everystate"],
            "rustc": tools["rust"],
            "cargo": tools["rust"],
        }
    else:
        return {}
    return {key: value for key, text in fields.items() if (value := version(key, text))}


def describe(name, program, entries, selected):
    if name in JOURNAL:
        scope, requirements = JOURNAL[name]
        scopes = [scope]
    else:
        scopes = entries[name]["scopes"]
        requirements = entries[name]["requires"]
    paths = sorted(
        {*program.inputs, ev.RUNNER, "projects/verification-platform/owner_evidence.py"}
    )
    if not all(safe_path(path) for path in paths):
        raise ValueError("unsupported direct input")
    return {
        "producer": name,
        "status": "missing",
        "receipt": None,
        "duration_ms": None,
        "changed": [],
        "affected": sorted(selected.intersection(paths)),
        "inputs": paths,
        "scopes": scopes,
        "inventory": [],
        "controls": [],
        "versions": {},
        "limits": program.limits,
        "requires": requirements,
        "blocked": ev.blocked(program),
        "reproducer": f"python3 -B {ev.RUNNER} run {name} --timeout 1800",
    }


def observations(name, record):
    inventory = record["inventory"]
    if name in ev.owner.MODELS:
        # Rust logs can include extra cases and prefixes. Only publish known case names.
        inventory = [
            *ev.owner.LAWS[name][1],
            *ev.owner.NATIVE[name],
            *(
                p
                for p, expected in ev.owner.configs(name).items()
                if expected == "pass"
            ),
        ]
    controls = [*record["controls"], *record.get("checker_controls", [])]
    if any(
        not re.fullmatch(r"[a-zA-Z0-9_./:-]{1,160}", label)
        for label in (*inventory, *controls)
    ):
        raise ValueError("unsafe inventory")
    return {"inventory": sorted(inventory), "controls": sorted(controls)}


def diagnose(store, row, key):
    row.update(status="invalid", receipt=key)
    try:
        packet = ev.inspect(store, key)
        if (
            packet["producer"] != row["producer"]
            or not packet["inputs"].keys() <= set(row["inputs"])
            or not all(HEX.fullmatch(value) for value in packet["inputs"].values())
        ):
            return
        row.update(
            **observations(row["producer"], packet["observation"]),
            versions=versions(store, packet),
            duration_ms=packet["duration_ns"] // 1_000_000,
            changed=packet["changed"],
            status="stale" if packet["changed"] else "current",
        )
    except INVALID:
        # Some owner validators reject a changed property or model before returning drift.
        # Keep the failed inspection and compare only this producer's trusted paths.
        try:
            data = ev.get(store, key)
            retained = json.loads(data, object_pairs_hook=catalog.unique_fields)[
                "inputs"
            ]
            for path in row["inputs"]:
                try:
                    actual = ev.digest((catalog.ROOT / path).read_bytes())
                except OSError:
                    actual = None
                if actual is None or retained.get(path) != actual:
                    row["changed"].append(path)
        except INVALID:
            pass


def current_scheduler_design(store, journal):
    """Only a first submission can select the newest design receipt."""
    name = ev.owner.JOURNAL
    if journal is None:
        latest, truncated = newest(store)
        if truncated or name not in latest:
            raise ValueError("missing or incomplete design history")
        key = latest[name][1]
    else:
        key = journal["design"]
    row = describe(name, ev.programs()[name], catalog.load_catalog(), set())
    diagnose(store, row, key)
    if row["status"] != "current":
        raise ValueError("missing or invalid Scheduler design")
    return key


def report(store, changed=(), preflight=False):
    if len(changed) > 64 or not all(safe_path(value) for value in changed):
        raise ValueError("invalid change selection")
    selected = set(changed)
    entries = catalog.load_catalog()
    latest, truncated = newest(store)
    expected = pins()
    rows = []
    programs = ev.programs()
    for name, program in programs.items():
        row = describe(name, program, entries, selected)
        row["pins"] = {tool: expected.get(tool) for tool in required(program)}
        if truncated:
            row["status"] = "unknown"
        elif name in latest:
            diagnose(store, row, latest[name][1])
        rows.append(row)
    for row in rows:
        for field in ("inputs", "changed", "inventory", "controls"):
            limit = MAX_PATHS if field in ("inputs", "changed") else MAX_LABELS
            if len(row[field]) > limit:
                row[field] = row[field][:limit]
                truncated = True
    wanted = sorted({tool for row in rows for tool in row["pins"]})
    tools = [probe(name, expected.get(name)) for name in wanted] if preflight else []
    matches = []
    for name, entry in entries.items():
        if name in programs:
            continue
        affected = selected.intersection(entry["sources"] + [entry["entrypoint"]])
        if affected:
            matches.append({
                "id": name,
                "command": entry["command"],
                "local_only": entry["local_only"],
                "affected": sorted(affected),
            })
    return {
        "schema": 1,
        "advisory": True,
        "truncated": truncated,
        "producers": rows,
        "catalog_matches": matches,
        "tools": tools,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--store", type=Path, default=STORE)
    parser.add_argument("--changed", action="append", default=[], metavar="REPO_PATH")
    parser.add_argument(
        "--preflight", action="store_true", help="probe local tool versions separately"
    )
    parser.add_argument("--json", action="store_true", help="compact dashboard JSON")
    args = parser.parse_args()
    try:
        result = report(args.store, args.changed, args.preflight)
        if args.json:
            output = ev.encode(result)
            for field in ("inputs", "changed"):
                if len(output) <= MAX_JSON:
                    break
                for row in result["producers"]:
                    row[field] = []
                result["truncated"] = True
                output = ev.encode(result)
            if len(output) > MAX_JSON:
                raise ValueError("diagnostics response too large")
            print(output.decode("ascii"))
        else:
            print(json.dumps(result, indent=2, sort_keys=True))
    except INVALID:
        print(
            "Diagnostics unavailable. Check the catalog, store and repository-relative inputs.",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
