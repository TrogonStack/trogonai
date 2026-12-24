"""Find existing verification commands without running them."""

import argparse
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CATALOG = Path(__file__).with_suffix(".json")
TOOLS = {
    "tlc-model": "tla",
    "lean-model": "lean",
    "lean-source": "lean",
    "hydro-scenarios": "hydro",
}
SCOPES = {
    "tla-check": {"tlc-model"},
    "decider-store": {"lean-model", "tlc-model", "rust-tests", "trace-conformance"},
    "scheduler-journal": {"lean-model", "tlc-model", "rust-tests"},
    "journal-source-proof": {"lean-source"},
    "scheduler-proof": {"lean-source"},
    "durable-nats-lean": {"lean-model"},
    "durable-nats-tlc": {"tlc-model", "rust-tests"},
    "hydro": {"hydro-scenarios"},
    "proof-orders": {"hydro-scenarios", "rust-tests"},
}
FIELDS = {"id", "scopes", "sources", "guide", "requires", "controls", "limits"}
TLA_PAIR = {
    "tlaworkspace/decider-journal/Guarded.cfg": "pass",
    "tlaworkspace/decider-journal/RefreshGuard.cfg": "violation AtMostOnce",
}


def launcher(name):
    if name == "tla-check":
        return (
            ".config/mise/tasks/tla/check",
            "mise run --skip-tools tla:check " + " ".join(TLA_PAIR),
        )
    if name == "durable-nats-lean":
        path = "projects/durable-nats/lean/check.sh"
        return path, path
    if name == "durable-nats-tlc":
        return f".config/mise/tasks/check/{name}", f"mise run --skip-tools check:{name}"
    return f".config/mise/tasks/verification/{name}", f"mise run verification:{name}"


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate JSON field")
    return fields


def load_catalog(path=CATALOG, root=ROOT):
    rows = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
    if not isinstance(rows, list):
        raise TypeError("expected a list of checks")
    entries = {}
    for row in rows:
        if not isinstance(row, dict) or set(row) != FIELDS:
            raise ValueError(f"expected fields: {', '.join(sorted(FIELDS))}")
        for key in FIELDS - {"scopes", "sources"}:
            if not isinstance(row[key], str) or not row[key].strip():
                raise ValueError(f"expected text for {key}")
        name = row["id"]
        if name not in SCOPES:
            raise ValueError(f"unknown check: {name}")
        if name in entries:
            raise ValueError(f"duplicate check: {name}")
        for key in ("scopes", "sources"):
            values = row[key]
            if (
                not isinstance(values, list)
                or not values
                or not all(isinstance(v, str) for v in values)
            ):
                raise ValueError(f"{name}: expected a list of {key}")
            if len(values) != len(set(values)):
                raise ValueError(f"{name}: duplicate {key}")
        if set(row["scopes"]) != SCOPES[name]:
            raise ValueError(
                f"{name}: expected scopes {', '.join(sorted(SCOPES[name]))}"
            )

        entrypoint, command = launcher(name)
        for value in [entrypoint, row["guide"], *row["sources"]]:
            file = root / value
            if (
                Path(value).is_absolute()
                or not file.resolve().is_relative_to(root)
                or not file.is_file()
            ):
                raise ValueError(f"{name}: missing or external file: {value}")
        if not (root / entrypoint).stat().st_mode & 0o111:
            raise ValueError(f"{name}: launcher is not executable")
        tools = sorted(TOOLS[s] for s in row["scopes"] if s in TOOLS)
        for tool, suffix in {"tla": ".tla", "lean": ".lean", "hydro": ".rs"}.items():
            if tool in tools and not any(
                source.endswith(suffix) for source in row["sources"]
            ):
                raise ValueError(f"{name}: missing {suffix} source")
        if name == "tla-check":
            for cfg, expected in TLA_PAIR.items():
                if cfg not in row["sources"] or not (root / cfg).read_text().startswith(
                    f"\\* expect: {expected}\n\\* spec: JournalRecovery.tla\n"
                ):
                    raise ValueError(
                        f"{name}: unexpected model or expectation for {cfg}"
                    )
        entries[name] = dict(
            row,
            entrypoint=entrypoint,
            command=command,
            tools=tools,
            local_only="hydro" in tools,
        )
    missing = SCOPES.keys() - entries.keys()
    if missing:
        raise ValueError(f"missing checks: {', '.join(sorted(missing))}")
    return entries


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(dest="action", required=True)
    listing = commands.add_parser("list", help="list commands from the repository root")
    listing.add_argument("--tool", choices=sorted(set(TOOLS.values())))
    show = commands.add_parser("show", help="show scope, controls and limitations")
    show.add_argument("id", choices=sorted(SCOPES))
    for parser in (listing, show):
        parser.add_argument("--json", action="store_true")
    commands.add_parser("check", help="validate the catalog and its references")
    args = cli.parse_args()
    try:
        entries = load_catalog()
    except (OSError, ValueError, TypeError, RuntimeError) as error:
        cli.exit(1, f"Invalid catalog: {error}\n")
    if args.action == "check":
        print(
            f"Validated {len(entries)} catalog entries. No verification commands ran."
        )
        return
    if args.action == "list":
        rows = [e for e in entries.values() if not args.tool or args.tool in e["tools"]]
    else:
        rows = [entries[args.id]]
    if args.json:
        print(json.dumps(rows if args.action == "list" else rows[0], indent=2))
        return
    for row in rows:
        local = " [local only]" if row["local_only"] else ""
        print(f"{row['id']}{local} ({', '.join(row['scopes'])})\n  {row['command']}")
        if args.action == "show":
            for key in ("requires", "controls", "limits", "guide", "entrypoint"):
                print(f"  {key.capitalize()}: {row[key]}")
            print("  Sources:\n    " + "\n    ".join(row["sources"]))


if __name__ == "__main__":
    main()
