"""Discover bounded library loops from actual compiled factory harness metadata."""
import json
from pathlib import Path
import re
import subprocess
import tomllib

from factory_results import ACCEPT, ASSERTIONS, PREFIX
from setup import PIN

CRATE = "sha1_smol"
VERSION = "1.0.1"
FUNCTION = "sha1_smol::Sha1State::process"
SOURCE = "crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/journal/record.rs"
CLONE = ("<std::collections::BTreeMap<K,V,A>asstd::clone::Clone>::clone::clone_subtree::"
         "<'_,trogon_decider_runtime::HeaderName,trogon_decider_runtime::HeaderValue,std::alloc::Global>")
ALLOC = r"(?:[A-Za-z_][A-Za-z0-9_]*::)*alloc"
PARENT_LINKS = (rf"(?P<alloc>{ALLOC})::collections::btree::node::NodeRef::<"
                r"(?P=alloc)::collections::btree::node::marker::Mut<'_>,"
                r"trogon_decider_runtime::HeaderName,trogon_decider_runtime::HeaderValue,"
                r"(?P=alloc)::collections::btree::node::marker::Internal>"
                r"::correct_childrens_parent_links::<std::ops::RangeInclusive<usize>>")
BTREE = {
    ("alloc/src/collections/btree/map.rs", "272", "25"): "header-map clone subtree",
    ("alloc/src/collections/btree/map.rs", "253", "25"): "header-map clone descendants",
    ("alloc/src/collections/btree/node.rs", "558", "9"): "header-node parent links",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def proof_attributes(harnesses):
    return all(h["crate_name"] == "trogon_scheduler" and h["original_file"] == SOURCE
               and h["attributes"]["kind"] == "Proof"
               and h["attributes"]["should_panic"] is False
               and h["attributes"]["stubs"] == [] and h["attributes"]["verified_stubs"] == []
               and h["is_automatically_generated"] is False and h["has_loop_contracts"] is False
               for h in harnesses)


def loop_name(loop):
    name = loop["name"]
    require(isinstance(name, str) and re.fullmatch(r"[A-Za-z0-9_$.]+\.[0-9]+", name),
            "Unexpected compiled loop identifier")
    return name


def resolve_loops(workspace, tools, log):
    workspace = Path(workspace).resolve()
    target = (workspace / "target/kani").resolve()
    require(target.is_dir(), "Compiled Kani target directory is missing")
    packages = tomllib.loads((workspace / "Cargo.lock").read_text())["package"]
    sha1 = [package for package in packages if package["name"] == CRATE]
    require(len(sha1) == 1 and sha1[0]["version"] == VERSION,
            "Unexpected SHA1 dependency version")

    matches = []
    expected = {PREFIX + name for name in ASSERTIONS}
    for path in target.rglob("*.kani-metadata.json"):
        require(path.resolve().is_relative_to(target), "Kani metadata escapes target directory")
        metadata = json.loads(path.read_text())
        if metadata["crate_name"] != "trogon_scheduler":
            continue
        harnesses = metadata["proof_harnesses"]
        names = {h["pretty_name"] for h in harnesses}
        require(harnesses and len(harnesses) == len(names) and names <= expected,
                "Unexpected compiled factory harness inventory")
        require(metadata["unsupported_features"] == [] and proof_attributes(harnesses),
                "Unexpected compiled factory proof attributes")
        if names == expected:
            matches.append(metadata)
    require(len(matches) == 1, "Missing or ambiguous complete scheduler codegen metadata")
    accepted = next(h for h in matches[0]["proof_harnesses"] if h["pretty_name"] == PREFIX + ACCEPT)
    symtab = Path(accepted["goto_file"])
    require(str(symtab).endswith(".symtab.out"), "Unexpected Kani goto artifact suffix")
    linked = Path(str(symtab)[:-len(".symtab.out")] + ".out").resolve()
    require(linked.is_relative_to(target) and linked.is_file(),
            "Linked factory artifact is missing or escapes target directory")
    result = subprocess.run([str(Path(tools) / "bin/cbmc"), "--show-loops", "--json-ui", str(linked)],
                            capture_output=True, text=True, timeout=60)
    Path(log).write_text(result.stdout + result.stderr)
    require(result.returncode == 0, "CBMC loop discovery failed")
    output = json.loads(result.stdout)
    require(isinstance(output, list), "Unexpected CBMC loop output")
    inventories = [item["loops"] for item in output if "loops" in item]
    require(len(inventories) == 1 and isinstance(inventories[0], list),
            "Missing or ambiguous CBMC loop inventory")
    loops = inventories[0]
    sha1_loops = [loop for loop in loops if loop["sourceLocation"].get("function") == FUNCTION]
    require(len(sha1_loops) == 1, "Missing or ambiguous SHA1 process loop")
    sha1_loop = sha1_loops[0]
    location = sha1_loop["sourceLocation"]
    require(location["file"].replace("\\", "/").endswith(f"/{CRATE}-{VERSION}/src/lib.rs")
            and location["line"] == "429" and location["column"] == "9",
            "Unexpected SHA1 process source provenance")
    name = loop_name(sha1_loop)
    require(name.endswith(".0"), "Unexpected SHA1 loop number")
    resolved = [{"id": name, "function": FUNCTION, "crate": CRATE, "version": VERSION,
                 "file": "src/lib.rs", "line": 429, "column": 9, "bound": 17}]
    found = {}
    for loop in loops:
        location = loop["sourceLocation"]
        function = "".join(location.get("function", "").split())
        if function != CLONE and not re.fullmatch(PARENT_LINKS, function):
            continue
        file = location["file"].replace("\\", "/")
        suffix = file.split("/lib/rustlib/src/rust/library/")[-1]
        key = (suffix, location["line"], location["column"])
        require(key in BTREE and key not in found
                and "/lib/rustlib/src/rust/library/" in file,
                "Unexpected or duplicate header-tree loop source provenance")
        require((function == CLONE) == suffix.endswith("/map.rs"),
                "Header-tree loop function disagrees with source")
        found[key] = loop
    require(set(found) == set(BTREE), "Missing compiled header-tree loops")
    for key, description in BTREE.items():
        file, line, column = key
        name = loop_name(found[key])
        require(name.endswith(".1" if line == "253" else ".0"), "Unexpected header-tree loop number")
        resolved.append({"id": name, "function": description, "crate": "alloc",
                         "rustc": PIN["rustc"], "file": file,
                         "line": int(line), "column": int(column), "bound": 1})
    require(len({loop["id"] for loop in resolved}) == len(resolved),
            "Duplicate compiled loop identifiers")
    return {"unwindset": "memcmp.0:17," + ",".join(f"{loop['id']}:{loop['bound']}" for loop in resolved),
            "loops": resolved}
