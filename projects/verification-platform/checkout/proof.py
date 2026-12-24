"""Check the compiler projection, proof inventory and compiled negative controls."""

import os
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

from extract import RUST, charon, expect, project
from render import render

HERE = Path(__file__).resolve().parent
THEOREMS = [
    "decisionRefines",
    "evolutionRefines",
    "wireRoundTrip",
    "canonicalWire",
    "validEmission",
    "captureRequiresAuthorization",
    "lateAuthorization",
    "composedReplay",
    "terminal",
    "atMostOneCapture",
    "staleWriter",
    "redelivery",
    "rejectGap",
    "projectionReplay",
    "fromCommandsToDatabase",
    "recoveredTrace",
    "silentProvider",
    "timeoutIsNotSuccess",
    "noSecondRequest",
    "atMostOneRequest",
    "duplicateCallback",
    "projectAppend",
    "deliverPrefix",
    "deliverySchedule",
    "checkoutPrefix",
    "checkoutRecovery",
    "orderedOffers",
    "noOmission",
    "everyPremise",
    "noSilentException",
    "violationBlocks",
    "unknownBlocks",
    "expiredReview",
    "independentReview",
    "reachableClosure",
]
CONTROLS = {
    "capture": ("decisionRefines", "decideRust .Uncertain .Capture = some .Captured"),
    "revive": ("evolutionRefines", "evolveRust .Pending .TimedOut = some .Authorized"),
    "wire": ("wireRoundTrip", "decode (encode .Captured) = some .TimedOut"),
}


def extract(directory, output):
    env = dict(
        os.environ,
        RUSTUP_TOOLCHAIN=RUST,
        CARGO_INCREMENTAL="0",
        CARGO_PROFILE_DEV_DEBUG="0",
    )
    subprocess.run(charon(output), cwd=directory, env=env, check=True, timeout=900)
    return project(output)


def check_lean(path, expected=()):
    result = subprocess.run(
        ["lean", "-DwarningAsError=true", path],
        text=True,
        timeout=180,
        capture_output=True,
        cwd=HERE,
        check=False,
    )
    output = result.stdout + result.stderr
    path.with_suffix(".log").write_text(output)
    expect(result.returncode == 0, f"Lean failed. See {path.with_suffix('.log')}")
    facts = {}
    for line in output.splitlines():
        fact = re.fullmatch(
            r"'(\w+)' (?:does not depend on any axioms|depends on axioms: \[(.*)\])",
            line,
        )
        expect(fact and fact[1] not in facts, f"unexpected Lean output {line}")
        axioms = fact[2].split(", ") if fact[2] else []
        expect(
            set(axioms) <= {"propext", "Quot.sound", "Classical.choice"},
            "unsupported proof axiom",
        )
        facts[fact[1]] = axioms
    expect(list(facts) == list(expected), "incomplete theorem inventory")
    return facts


def laws():
    source = "\n".join(
        (HERE / file).read_text()
        for file in ("Checkout.lean", "Delivery.lean", "Governance.lean")
    )
    inventory = re.findall(r"^theorem (\w+)", source, re.MULTILINE)
    expect(inventory == THEOREMS, "review the changed Lean theorem inventory")
    return source


def prove(folder, profile, trace, table):
    path = folder / "Proof.lean"
    path.write_text(
        render(profile, table, trace)
        + laws()
        + "\n"
        + "".join(f"#print axioms {name}\n" for name in THEOREMS)
    )
    return check_lean(path, THEOREMS)


def control(folder, profile, trace, name):
    theorem, witness = CONTROLS[name]
    with tempfile.TemporaryDirectory(dir=HERE) as tmp:
        directory = Path(tmp)
        for filename in ("Cargo.toml", "Cargo.lock"):
            shutil.copyfile(HERE / "rust" / filename, directory / filename)
        for tree in ("src", "tests"):
            shutil.copytree(HERE / "rust" / tree, directory / tree)
        subprocess.run(
            [
                "patch",
                "-t",
                "-F",
                "0",
                "-p1",
                "-i",
                HERE / "controls" / (name + ".patch"),
            ],
            cwd=directory,
            check=True,
            timeout=30,
        )
        table = extract(directory, folder / (name + ".llbc"))
    prefix = render(profile, table, trace)
    source = laws()
    start = source.index("theorem " + theorem + " ")
    end = source.index("\n\n", start)
    path = folder / (name + ".lean")
    path.write_text(prefix + source[start:end] + "\n")
    result = subprocess.run(
        ["lean", path],
        cwd=HERE,
        text=True,
        capture_output=True,
        timeout=180,
        check=False,
    )
    log = result.stdout + result.stderr
    path.with_suffix(".log").write_text(log)
    expect(
        result.returncode == 1 and "Tactic `rfl` failed" in log,
        f"missing {name} theorem failure",
    )
    path = folder / (name + "Witness.lean")
    path.write_text(prefix + f"example : {witness} := by rfl\n")
    check_lean(path)
    return {"rejected": theorem, "counterexample": witness}
