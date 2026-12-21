"""Check the reviewed source snapshot, Lean proofs, axiom reports and mutations."""

import hashlib
import json
import platform
import re
import subprocess
from pathlib import Path

from controls import CONTROLS
from inventory import GROUPS, REQUIRED_CONTROLS, REVISION, SOURCES

HERE = Path(__file__).resolve().parent
LEAN = "293d5d0c0c3f3dded4688b3ccd6a33939ac5102b"
ALLOWED = {"propext", "Quot.sound", "Classical.choice"}


def require(condition, reason):
    if not condition:
        raise SystemExit(reason)


def check_sources():
    print(f"Hand translation of {REVISION}. Rust equivalence remains unproved.")
    sources = {}
    for name, digest in SOURCES.items():
        path = HERE.parent / "src" / f"{name}.rs"
        raw = path.read_bytes()
        actual = hashlib.sha256(raw).hexdigest()
        require(actual == digest, f"Rust drift in {name}.rs: {actual}, expected {digest}")
        sources[name] = raw.decode()
    used = set()
    for group, (module, names, bindings) in GROUPS.items():
        require(names and bindings, f"Empty theorem group: {group}")
        for binding in bindings.split():
            file, symbol = binding.split(".")
            used.add(file)
            pattern = rf"\b(?:fn|struct) {symbol}\b"
            if binding == "clock.now":
                pattern += r"\(&self, now: MonotonicMillis\)"
            require(
                len(re.findall(pattern, sources[file])) == 1,
                f"Missing or ambiguous Rust declaration: {binding}",
            )
        print(f"{group} | {module} [{names}] | {bindings}")
    require(used == SOURCES.keys(), "Source inventory mismatch")


def run_lean(code, expected):
    args = ["lean", "-j2", "-DwarningAsError=true", "--json", "--stdin"]
    if expected == 1:
        # Mutating a guard can make a baseline simplification lemma redundant.
        args.append("-Dlinter.unusedSimpArgs=false")
    process = subprocess.run(
        args,
        check=False,
        input=code,
        text=True,
        capture_output=True,
        timeout=90,
        cwd=HERE,
    )
    require(
        process.returncode == expected and not process.stderr,
        f"Unexpected Lean result {process.returncode}\n{process.stdout}{process.stderr}",
    )
    return [json.loads(line) for line in process.stdout.splitlines()]


def audit(messages, expected):
    seen = set()
    for message in messages:
        data = message["data"]
        match = re.fullmatch(
            r"'(\w+\.\w+)' (?:does not depend on any axioms|depends on axioms: \[(.*)\])", data
        )
        require(message["severity"] == "information" and match, f"Unexpected diagnostic: {data}")
        name, axioms = match.groups()
        require(name not in seen, f"Duplicate report: {name}")
        seen.add(name)
        if axioms:
            require(set(axioms.split(", ")) <= ALLOWED, f"Undeclared axiom: {data}")
    require(seen == expected, f"Missing or extra axiom reports: {seen ^ expected}")


def witness(module, proposition):
    return f"\nopen {module} in\nexample : {proposition} := by decide\n"


def prove(module, names):
    code = (HERE / f"{module}.lean").read_text()
    require(code.startswith("import Init\n") and code.count("import ") == 1, "Expected only Init")
    require(
        not re.search(
            r"\b(sorry|admit|axiom|unsafe|native_decide|implemented_by)\b|#|set_option (?!autoImplicit false)",
            code,
        ),
        f"Proof gap or unexpected command in {module}",
    )
    declared = re.findall(r"^theorem (\w+)", code, re.MULTILINE)
    require(sorted(declared) == sorted(names), f"{module} theorem inventory mismatch: {declared}")
    expected = {f"{module}.{name}" for name in names}
    examples = "".join(witness(module, prop) for _, target, _, _, prop in CONTROLS if target in expected)
    reports = "".join(f"#print axioms {name}\n" for name in sorted(expected))
    audit(run_lean(code + examples + reports, 0), expected)
    print(f"PASS {module} proofs, witnesses and axiom reports", flush=True)
    return code


def control(code, name, target, original, replacement, proposition):
    module, theorem = target.split(".")
    require(code.count(original) == 1 and original != replacement, f"{name}: missing or ambiguous change")
    changed = code.replace(original, replacement)
    require(
        code.index(original) < code.index("theorem " + theorem),
        f"{name}: mutation must precede {target}",
    )
    test = changed + witness(module, proposition)
    lines = test.splitlines()
    failed = set()
    for message in run_lean(test, 1):
        line = message["pos"]["line"]
        data = message["data"]
        require(message["severity"] == "error", f"{name}: unexpected message {data}")
        if (
            line == len(lines)
            and data.startswith("Tactic `decide` proved that the proposition")
            and data.endswith("is false")
        ):
            failed.add("witness")
            continue
        decl = next((s for s in reversed(lines[:line]) if re.match(r"^[a-z]", s)), "")
        require(
            decl.startswith("theorem ")
            and data.startswith(("Tactic ", "unsolved goals", "Type mismatch", "omega ")),
            f"{name}: unexpected failure at {line}: {data}",
        )
        failed.add(decl.split()[1])
    require({theorem, "witness"} <= failed, f"{name}: expected {target} and false witness, got {failed}")
    print(f"PASS {name} invalidates {target} and its witness", flush=True)


def main():
    version = subprocess.check_output(["lean", "--version"], text=True).strip()
    require(version.startswith("Lean (version 4.34.0,") and LEAN in version, version)
    require(platform.python_version() == "3.14.5", "Expected Python 3.14.5")
    print(version)
    check_sources()
    modules = {}
    required = {}
    for group, (module, names, _) in GROUPS.items():
        modules.setdefault(module, []).extend(names.split())
        for rule in REQUIRED_CONTROLS[group].split():
            required[rule] = {f"{module}.{name}" for name in names.split()}
    require(GROUPS.keys() == REQUIRED_CONTROLS.keys(), "Control group mismatch")
    require(set(modules) == {p.stem for p in HERE.glob("*.lean")}, "Lean module inventory mismatch")
    require(sorted(required) == sorted(c[0] for c in CONTROLS), "Mutation inventory mismatch")
    files = {module: prove(module, names) for module, names in modules.items()}
    for name, target, *args in CONTROLS:
        require(target in required[name], f"{name}: unexpected proof target {target}")
        control(files[target.split(".")[0]], name, target, *args)


if __name__ == "__main__":
    main()
