"""Run bounded, typed checks on a trusted Git snapshot with no signing environment."""

import json
import os
import re
import tempfile
import tomllib
from pathlib import Path

import evidence as ev

_FIELDS = {
    "lean": {"file", "control", "theorems"},
    "tlc": {"file", "control", "violation"},
    "hydro": {"manifest", "target", "tests", "controls"},
}
_NAME = r"[a-zA-Z_][a-zA-Z_0-9]*"
_PATH = r"(?:[A-Za-z0-9_][A-Za-z0-9_.-]*/)*[A-Za-z0-9_][A-Za-z0-9_.-]*"
_TLC = ev.ROOT / ".config/mise/tasks/tla/check"
_HYDRO = ev.ROOT / "projects/hydro-verification"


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
        _require(
            isinstance(method, str)
            and method in _FIELDS
            and check.keys() == {"id", "objective", "method"} | _FIELDS[method],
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
            continue
        suffix = ".lean" if method == "lean" else ".cfg"
        _require(
            check["file"] != check["control"]
            and all(check[key].endswith(suffix) for key in ("file", "control")),
            f"{label}: use distinct {suffix} inputs for the check and its control",
        )
        if method == "lean":
            _names(check["theorems"], rf"{_NAME}(?:\.{_NAME})*")
            _require(
                check["control"] not in check["theorems"], f"{label}: repeated control"
            )
        else:
            _require(
                _match(_NAME, check["violation"]) and len(check["violation"]) <= 256,
                f"{label}: expected the violated invariant name",
            )


def _read(root, name):
    path = root / name
    _require(path.resolve() == path, f"expected a regular, unlinked input for {name}")
    return ev.artifact(path)


def _execute(argv, timeout=180, expected=0, **settings):
    env = {
        k: os.environ[k]
        for k in (
            "HOME",
            "PATH",
            "TMPDIR",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "XDG_CACHE_HOME",
        )
        if k in os.environ
    }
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
                "--json",
                "-DwarningAsError=true",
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


def _tlc(root, spec, inputs):
    configs = (spec["file"], spec["control"])
    outcomes = ("pass", "violation " + spec["violation"])
    models = set()
    for config, outcome in zip(configs, outcomes):
        lines = inputs[config].decode().splitlines()
        _require(
            lines and lines[0] == r"\* expect: " + outcome,
            f"wrong expectation in {config}",
        )
        # Keep the model selected by the launcher inside the same checked directory.
        folder = Path(config).parent
        if len(lines) > 1 and lines[1].startswith(r"\* spec:"):
            model = lines[1].split(":", 1)[1].strip()
        else:
            files = list((root / folder).glob("*.tla"))
            _require(len(files) == 1, "select a TLC model on the second config line")
            model = files[0].name
        _require(_match(_NAME + r"\.tla", model), "invalid TLC model name")
        models.add(str(folder / model))
    _require(len(models) == 1, "both TLC configs must select the same model")
    module = models.pop()
    inputs[module] = _read(root, module)
    output = _execute((str(_TLC), *configs), timeout=1800, MISE_PROJECT_ROOT=str(root))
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
            "launcher": ev.digest(_TLC.read_bytes()),
        },
    )


def _hydro(root, spec, inputs):
    _require(
        not any(os.environ.get(k) for k in ("GITHUB_ACTIONS", "CI")),
        "Hydro is local only",
    )
    manifest = spec["manifest"]
    package = tomllib.loads(inputs[manifest].decode())
    _require(
        any(
            "hydro_lang" in package.get(k, {})
            for k in ("dependencies", "dev-dependencies")
        ),
        "expected a direct hydro_lang dependency",
    )
    lock = str(Path(manifest).with_name("Cargo.lock"))
    inputs[lock] = _read(root, lock)
    names = spec["tests"] + spec["controls"]
    output = _execute(
        (
            "mise",
            "-C",
            str(_HYDRO),
            "exec",
            "--",
            "cargo",
            "test",
            "--locked",
            "--manifest-path",
            str(root / manifest),
            "--test",
            spec["target"],
            "--",
            "--show-output",
            "--exact",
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
    for spec in checks:
        method = spec["method"]
        try:
            inputs = {
                spec[k]: _read(root, spec[k])
                for k in ("file", "control", "manifest")
                if k in spec
            }
            if method == "lean":
                inventory, controls, observation = _lean(spec, inputs)
            elif method == "tlc":
                inventory, controls, observation = _tlc(root, spec, inputs)
            else:
                inventory, controls, observation = _hydro(root, spec, inputs)
            _require(
                all(_read(root, name) == data for name, data in inputs.items()),
                "input changed during check",
            )
            packet = ev.encode(
                {
                    "schema": 1,
                    "check": spec,
                    "observation": observation,
                    "inputs": {k: ev.digest(v) for k, v in inputs.items()},
                }
            )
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
    return rows
