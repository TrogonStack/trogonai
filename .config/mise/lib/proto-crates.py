#!/usr/bin/env python3
"""Generates each Rust protobuf crate listed in .config/buf/proto-crates.toml."""

import argparse
from graphlib import CycleError, TopologicalSorter
import json
from pathlib import Path
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[3]
TEMPLATE = ROOT / ".config/buf/buf.gen.yaml"
MAP = ROOT / ".config/buf/proto-crates.toml"
OUT = "    out: src/gen\n"
# buffa-types owns these, and the generator already points at it.
RUNTIME_PACKAGES = {"google.protobuf"}


def contains(prefix, name):
    return name == prefix or name.startswith(f"{prefix}.")


def owner(package, crates):
    matches = [(len(prefix), name) for name, crate in crates.items() for prefix in crate["packages"] if contains(prefix, package)]
    if not matches:
        raise SystemExit(f"{package} has no crate; add its prefix to {MAP.relative_to(ROOT)}")
    longest = max(length for length, _ in matches)
    owners = {name for length, name in matches if length == longest}
    if len(owners) > 1:
        raise SystemExit(f"{package} is listed under more than one crate: {', '.join(sorted(owners))}")
    return owners.pop()


def message_types(messages, scope):
    for message in messages:
        name = f"{scope}.{message['name']}"
        yield name, message
        yield from message_types(message.get("nestedType", []), name)


def package_references(files):
    """Maps each package to the packages whose types its messages hold."""
    packages = {file["package"] for file in files}
    homes = {}
    for file in files:
        scope = f".{file['package']}"
        for name, message in message_types(file.get("messageType", []), scope):
            homes[name] = file["package"]
            homes |= {f"{name}.{enum['name']}": file["package"] for enum in message.get("enumType", [])}
        homes |= {f"{scope}.{enum['name']}": file["package"] for enum in file.get("enumType", [])}
    references = {package: set() for package in packages}
    for file in files:
        fields = list(file.get("extension", []))
        for _, message in message_types(file.get("messageType", []), f".{file['package']}"):
            fields += message.get("field", []) + message.get("extension", [])
        references[file["package"]] |= {homes[field["typeName"]] for field in fields if "typeName" in field}
    return {
        package: used - RUNTIME_PACKAGES - {package}
        for package, used in references.items()
        if package not in RUNTIME_PACKAGES
    }


def plan(references, crates):
    """Returns the packages and external packages of each crate."""
    owners = {package: owner(package, crates) for package in references}
    plans = {name: {"own": set(), "extern": {}} for name in crates}
    for package, used in references.items():
        crate = plans[owners[package]]
        crate["own"].add(package)
        crate["extern"] |= {other: owners[other] for other in used if owners[other] != owners[package]}
    empty = [name for name, crate in plans.items() if not crate["own"]]
    if empty:
        raise SystemExit(f"No generated package belongs to {', '.join(empty)}")
    try:
        TopologicalSorter({name: set(crate["extern"].values()) for name, crate in plans.items()}).prepare()
    except CycleError as error:
        raise SystemExit(f"Crates depend on each other: {' -> '.join(error.args[1])}") from None
    return plans


def options(crate, packages):
    excluded = sorted(packages - crate["own"])
    # The plugin also drops every package below an excluded one.
    hidden = [f"{name} (below {parent})" for name in crate["own"] for parent in excluded if contains(parent, name)]
    if hidden:
        raise SystemExit(f"Excluding other crates' packages would drop {', '.join(sorted(hidden))}")
    exclude = [f"exclude_package=.{package}" for package in excluded]
    extern = [
        f"extern_path=.{package}=::{name.replace('-', '_')}::{package.replace('.', '::')}"
        for package, name in sorted(crate["extern"].items())
    ]
    return exclude, extern


def render(template, out, exclude, extern):
    head, *plugins = template.split("  - local: ")
    if len(plugins) != 2 or any(plugin.count(OUT) != 1 for plugin in plugins):
        raise SystemExit(f"{TEMPLATE.relative_to(ROOT)} must run two plugins that write to src/gen")
    rendered = [head]
    for plugin, added in zip(plugins, (exclude + extern, exclude), strict=True):
        if "    opt:\n" not in plugin:
            plugin += "    opt:\n"
        lines = "".join(f"      - {option}\n" for option in added)
        plugin = plugin.replace("    opt:\n", f"    opt:\n{lines}")
        rendered.append(plugin.replace(OUT, f"    out: {json.dumps(out)}\n"))
    return "  - local: ".join(rendered)


def generated_files(buf, template):
    excluded = [
        line.removeprefix("      - ").split(" #")[0].strip()
        for line in template.splitlines()
        if line.startswith("      - proto/")
    ]
    paths = [argument for path in excluded for argument in ("--exclude-path", path)]
    command = [buf, "build", "proto", "--as-file-descriptor-set", "--exclude-source-info", "-o", "-#format=json", *paths]
    return json.loads(subprocess.check_output(command, cwd=ROOT))["file"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--buf", default="buf")
    parser.add_argument("--crate", action="append", help="generate only this crate")
    arguments = parser.parse_args()

    crates = tomllib.loads(MAP.read_text())["crates"]
    unknown = set(arguments.crate or ()) - crates.keys()
    if unknown:
        parser.error(f"unknown crate: {', '.join(sorted(unknown))}")
    template = TEMPLATE.read_text()
    references = package_references(generated_files(arguments.buf, template))
    plans = plan(references, crates)
    for name in arguments.crate or crates:
        exclude, extern = options(plans[name], references.keys())
        with tempfile.NamedTemporaryFile("w", suffix=".yaml") as config:
            config.write(render(template, f"{crates[name]['path']}/src/gen", exclude, extern))
            config.flush()
            subprocess.run([arguments.buf, "generate", "--template", config.name], cwd=ROOT, check=True)


if __name__ == "__main__":
    main()
