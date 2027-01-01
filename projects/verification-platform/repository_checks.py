"""Run bounded, typed checks on a trusted Git snapshot with no signing environment."""

import json
import os
import re
import shutil
import tempfile
import tomllib
from pathlib import Path

import evidence as ev
import repository_inputs as sources
from repository_project import save

_FIELDS = {
    "lean": {"file", "control", "theorems"},
    "tlc": {"file", "control", "violation"},
    "hydro": {"manifest", "target", "tests", "controls"},
}
_NAME = r"[a-zA-Z_][a-zA-Z_0-9]*"
_PATH = r"(?:[A-Za-z0-9_][A-Za-z0-9_.-]*/)*[A-Za-z0-9_][A-Za-z0-9_.-]*"


def _require(condition, message):
    if not condition:
        raise ValueError(message)


def _match(pattern, value):
    return isinstance(value, str) and re.fullmatch(pattern, value)


def _names(names, pattern):
    _require(
        isinstance(names, list)
        and 1 <= len(names) <= 64
        and all(_match(pattern, name) and len(name) <= 256 for name in names)
        and len(set(names)) == len(names),
        "use a nonempty list of distinct check names",
    )


def validate(checks: list) -> None:
    _require(
        isinstance(checks, list) and 1 <= len(checks) <= 32, "expected 1 to 32 checks"
    )
    ids = set()
    for check in checks:
        _require(isinstance(check, dict), "each check must be an object")
        method = check.get("method")
        optional = set()
        if method == "lean" and "statements" in check:
            optional.add("statements")
        if method == "hydro" and "expected_executions" in check:
            optional.add("expected_executions")
        _require(
            isinstance(method, str)
            and method in _FIELDS
            and check.keys()
            == {"id", "objective", "method"} | _FIELDS[method] | optional,
            "expected exact fields for a lean, tlc or hydro check",
        )
        label = check["id"]
        _require(
            _match(r"[a-z0-9_-]{1,64}", label) and label not in ids,
            "invalid or repeated check id",
        )
        ids.add(label)
        objective = check["objective"]
        _require(
            isinstance(objective, str)
            and objective.isprintable()
            and objective.strip() == objective
            and 1 <= len(objective.encode()) <= 1024,
            f"{label}: supply a one-line objective of up to 1024 bytes",
        )
        for key in ("file", "control", "manifest"):
            if key in check:
                name = check[key]
                _require(
                    _match(_PATH, name) and len(name) <= 256,
                    f"{label}: invalid {key} path",
                )
        if method == "hydro":
            _require(
                Path(check["manifest"]).name == "Cargo.toml"
                and _match(r"[A-Za-z0-9_][A-Za-z0-9_-]{0,127}", check["target"]),
                f"{label}: expected a Cargo.toml and test target",
            )
            for key in ("tests", "controls"):
                _names(check[key], rf"{_NAME}(?:::{_NAME})*")
            _require(
                set(check["tests"]).isdisjoint(check["controls"]),
                f"{label}: repeated control",
            )
            if "expected_executions" in check:
                counts = check["expected_executions"]
                _require(
                    isinstance(counts, dict)
                    and counts.keys() == set(check["tests"] + check["controls"])
                    and all(type(n) is int and n > 1 for n in counts.values()),
                    f"{label}: pin an execution count above one for every Hydro test and control",
                )
            continue
        suffix = ".lean" if method == "lean" else ".cfg"
        _require(
            check["file"] != check["control"]
            and all(check[key].endswith(suffix) for key in ("file", "control")),
            f"{label}: use distinct {suffix} inputs for the check and its control",
        )
        if method == "lean":
            _names(check["theorems"], rf"{_NAME}(?:\.{_NAME})*")
            if "statements" in check:
                statements = check["statements"]
                _require(
                    isinstance(statements, dict)
                    and statements.keys() == set(check["theorems"])
                    and all(
                        isinstance(value, str)
                        and value.isprintable()
                        and value.strip() == value
                        and 1 <= len(value.encode()) <= 4096
                        for value in statements.values()
                    ),
                    f"{label}: pin one complete Lean statement for each theorem",
                )
            _require(
                check["control"] not in check["theorems"], f"{label}: repeated control"
            )
        else:
            _require(
                _match(_NAME, check["violation"]) and len(check["violation"]) <= 256,
                f"{label}: expected the violated invariant name",
            )


def _execute(argv, timeout=180, expected=0, **settings):
    env = sources.environment()
    return ev.run_bounded(argv, timeout, dict(env, **settings), expected).decode()


def _lean_messages(source, names, control):
    first = source.count(b"\n") + 2
    audits = "".join(f"#print {name}\n#print axioms {name}\n" for name in names)
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "Check.lean"
        path.write_bytes(source + b"\n" + audits.encode())
        text = _execute(
            (
                "mise",
                "exec",
                ev.TOOLCHAIN,
                "--",
                "lean",
                *sources.LEAN_FLAGS,
                str(path),
            ),
            expected=int(control),
        )
    messages = [json.loads(line) for line in text.splitlines() if line.startswith("{")]
    lines = {
        m["pos"]["line"]: m["data"] for m in messages if m["severity"] == "information"
    }
    errors = [m["data"] for m in messages if m["severity"] == "error"]
    return first, lines, errors


def _lean(spec, inputs):
    names = spec["theorems"]
    line, data, errors = _lean_messages(inputs[spec["file"]], names, False)
    _require(not errors, "Lean reported errors")
    for i, name in enumerate(names):
        _require(
            data.get(line + 2 * i, "").startswith(f"theorem {name} ")
            and data.get(line + 2 * i + 1) == f"'{name}' does not depend on any axioms",
            f"missing axiom-free theorem {name}",
        )
        if "statements" in spec:
            # Treat the rendered statement as data, never insert repository text into Lean commands.
            statement = spec["statements"][name]
            header = data[line + 2 * i].split(" :=\n", 1)[0]
            _require(
                header == f"theorem {name} : {statement}",
                f"statement or hypotheses changed for {name}",
            )
    # Only a false proposition at the same named theorem is a useful control.
    expected = data[line].rsplit(" :=\n", 1)[0]
    pos, messages, errors = _lean_messages(inputs[spec["control"]], names[:1], True)
    match = len(errors) == 1 and re.fullmatch(
        r"Tactic `decide` proved that the proposition\n  (.+)\nis false",
        errors[0],
        re.DOTALL,
    )
    _require(
        match
        and messages.get(pos) == expected + " :=\nsorry"
        and " ".join(expected.split())
        == f"theorem {names[0]} : " + " ".join(match[1].split()),
        f"control must disprove {names[0]} with 'by decide' and the same statement",
    )
    return names, [spec["control"]], {"toolchain": ev.TOOLCHAIN, "refuted": names[0]}


def _tlc(spec, inputs):
    configs = (spec["file"], spec["control"])
    outcomes = ("pass", "violation " + spec["violation"])
    with tempfile.TemporaryDirectory() as stage:
        for key, data in inputs.items():
            path = Path(stage) / key
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        output = _execute(
            (str(sources.TLC), *configs), timeout=1800, MISE_PROJECT_ROOT=stage
        )
    counts = {}
    for config, outcome in zip(configs, outcomes):
        prefix = re.escape(f"{config}: {outcome}")
        count = ev.single(
            rf"^ok +{prefix} \(([0-9,]+) distinct states found\)$", output
        )
        counts[config] = int(count.replace(",", ""))
    _require(min(counts.values()) > 0, "TLC did not visit any states")
    # Parallel workers can reach the counterexample after different numbers of
    # states. Only the completed model has a repeatable exploration count.
    return (
        [spec["file"]],
        [spec["control"]],
        {
            "states": counts[spec["file"]],
            "violation": spec["violation"],
            "launcher": ev.digest(sources.TLC.read_bytes()),
        },
    )


def _hydro(root, spec):
    names = spec["tests"] + spec["controls"]
    # Keep Cargo's generated files out of this and subsequent source inventories.
    with tempfile.TemporaryDirectory(dir=root.parent) as stage:
        copy = Path(stage) / "source"
        for path in sources.hydro_files(root, sources.tracked_files(root)):
            target = copy / path.relative_to(root)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, target)
        output = _execute(
            (
                "mise",
                "-C",
                str(sources.HYDRO),
                "exec",
                "--",
                "cargo",
                "test",
                *sources.HYDRO_FLAGS,
                "--manifest-path",
                str(copy / spec["manifest"]),
                "--test",
                spec["target"],
                "--",
                *sources.HYDRO_TEST_FLAGS,
                *names,
            ),
            timeout=3600,
        )
    ev.single(
        rf"^test result: ok\. {len(names)} passed; 0 failed; 0 ignored; 0 measured; .*",
        output,
    )
    counts = {}
    for name in names:
        test = re.escape(name)
        ev.single(rf"^test {test} \.\.\. ok$", output)
        section = ev.single(
            rf"^---- {test} stdout ----\n((?s:.*?))(?=^---- |^successes:|^test result:|\Z)",
            output,
        )
        count = int(
            ev.single(
                r"^[^\n]+: ([0-9]+) Hydro executions(?: of production deciders)?$",
                section,
            )
        )
        _require(count > 1, f"insufficient Hydro exploration for {name}")
        counts[name] = count
    return spec["tests"], spec["controls"], {"executions": counts}


def run(root: Path, checks: list, directory: Path) -> list[dict]:
    validate(checks)
    root = root.resolve()
    rows = []
    contexts = {}
    for spec in checks:
        method = spec["method"]
        try:
            if method == "hydro":
                _require(
                    not any(os.environ.get(k) for k in ("GITHUB_ACTIONS", "CI")),
                    "Hydro is local only",
                )
            inputs = sources.collect(root, spec)
            if method == "lean":
                inventory, controls, observation = _lean(spec, inputs.files)
            elif method == "tlc":
                inventory, controls, observation = _tlc(spec, inputs.files)
            else:
                inventory, controls, observation = _hydro(root, spec)
            _require(
                inputs == sources.collect(root, spec), "input changed during check"
            )
            record = {
                "schema": 1,
                "check": spec,
                "observation": observation,
                "inputs": inputs.digests,
                "tools": inputs.tools,
            }
            validate_packet(spec, record)
            packet = ev.encode(record)
            _require(len(packet) <= 2 << 20, "evidence too large")
        except (
            OSError,
            KeyError,
            RuntimeError,
            IndexError,
            TypeError,
            UnicodeError,
            json.JSONDecodeError,
            tomllib.TOMLDecodeError,
        ):
            raise ValueError(
                f"{spec['id']}: check {method} tools, tracked input files and diagnostics"
            ) from None
        except ValueError as error:
            raise ValueError(f"{spec['id']}: {method}: {error}") from None
        rows.append(
            {
                "id": spec["id"],
                "objective": spec["objective"],
                "method": method,
                "inventory": inventory,
                "controls": controls,
                "digest": ev.put(directory, packet),
            }
        )
        contexts[rows[-1]["digest"]] = inputs.context
    save(directory / ".local-context", ev.encode(contexts))
    return rows


def validate_packet(spec: dict, packet: dict, row: dict | None = None) -> None:
    """Check historical facts against their declaration, independently of today's tools."""
    validate([spec])
    _require(
        isinstance(packet, dict)
        and packet.keys() == {"schema", "check", "inputs", "tools", "observation"}
        and type(packet["schema"]) is int
        and packet["schema"] == 1
        and ev.encode(packet["check"]) == ev.encode(spec),
        "evidence does not match the check definition or schema",
    )
    method = spec["method"]
    files, tools, observed = packet["inputs"], packet["tools"], packet["observation"]
    _require(
        isinstance(files, dict)
        and all(
            isinstance(k, str) and _match("[a-f0-9]{64}", v) for k, v in files.items()
        ),
        "invalid input digests",
    )
    toolchain = {
        "lean": r"github:leanprover/lean4@[a-zA-Z0-9._-]{1,64}",
        "tlc": r"TLC [0-9]+\.[0-9]+\.[0-9]+",
        "hydro": r"rust [0-9]+\.[0-9]+\.[0-9]+",
    }[method]
    identities = {"adapter", "inventory", "runner"}
    if method != "lean":
        identities.add("launcher")
    _require(
        isinstance(tools, dict)
        and tools.keys() == identities | {"toolchain"}
        and all(_match("[a-f0-9]{64}", tools[k]) for k in identities)
        and _match(toolchain, tools["toolchain"]),
        "missing or invalid tool identity",
    )
    _require(isinstance(observed, dict), "expected an observation")
    if method == "lean":
        _require(
            files.keys() == {spec["file"], spec["control"]}
            and observed
            == {"toolchain": tools["toolchain"], "refuted": spec["theorems"][0]},
            "expected Lean theorem and control evidence",
        )
    elif method == "tlc":
        configs = {spec["file"], spec["control"]}
        folder = Path(spec["file"]).parent
        _require(
            configs < files.keys()
            and Path(spec["control"]).parent == folder
            and all(
                Path(key).parent == folder
                and sources.MODULE.fullmatch(Path(key).name)
                and key == str(Path(key))
                for key in files.keys() - configs
            )
            and observed.keys() == {"states", "violation", "launcher"}
            and observed["launcher"] == tools["launcher"]
            and type(observed["states"]) is int
            and observed["states"] > 0
            and observed["violation"] == spec["violation"],
            "expected TLC model, state count and violation evidence",
        )
    else:
        manifest = spec["manifest"]
        counts = observed.get("executions")
        _require(
            files.keys() == {manifest, str(Path(manifest).with_name("Cargo.lock")), "."}
            and observed.keys() == {"executions"}
            and isinstance(counts, dict)
            and counts.keys() == set(spec["tests"] + spec["controls"])
            and all(type(n) is int and n > 1 for n in counts.values()),
            "expected Hydro source, lock and execution evidence",
        )
        for name, expected in spec.get("expected_executions", {}).items():
            _require(
                counts[name] == expected,
                f"{name}: expected {expected} Hydro executions, observed {counts[name]}",
            )
    if row is not None:
        _require(
            row
            == {
                "id": spec["id"],
                "method": method,
                "objective": spec["objective"],
                "inventory": spec.get("theorems")
                or spec.get("tests")
                or [spec["file"]],
                "controls": spec.get("controls") or [spec["control"]],
                "digest": ev.digest(ev.encode(packet)),
            },
            "check label, inventory, controls or digest changed",
        )


def compare(root: Path, spec: dict, packet: dict) -> list[str]:
    """Describe advisory misses. A match never approves or runs the check."""
    validate([spec])
    if not isinstance(packet, dict) or packet.get("check") != spec:
        return ["check definition changed"]
    try:
        validate_packet(spec, packet)
    except ValueError as error:
        return [str(error)]
    try:
        current = sources.collect(root.resolve(), spec)
    except (
        OSError,
        KeyError,
        RuntimeError,
        TypeError,
        UnicodeError,
        tomllib.TOMLDecodeError,
    ):
        raise ValueError(f"{spec['id']}: cannot read source or tool inputs") from None
    reasons = []
    for label, previous, actual in (
        ("input", packet["inputs"], current.digests),
        ("tool", packet["tools"], current.tools),
    ):
        for name in actual.keys() | previous.keys():
            if name not in previous:
                reasons.append(f"{label} added: {name}")
            elif name not in actual:
                reasons.append(f"{label} removed: {name}")
            elif previous[name] != actual[name]:
                reasons.append(f"{label} changed: {name}")
    if spec["method"] == "hydro":
        reasons.append("Hydro build scripts may depend on external inputs")
    if spec["method"] == "lean" and any(
        re.search(
            rb"\b(include_str|include_bytes|run_cmd|run_elab|run_tac|unsafe|IO)\b|#eval",
            data,
        )
        for data in current.files.values()
    ):
        reasons.append("Lean metaprogramming may depend on external inputs")
    return sorted(reasons)
