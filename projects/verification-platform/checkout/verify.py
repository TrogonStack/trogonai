"""Collect fresh checkout evidence from trusted local tools. No release or provider access."""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import proof
import scenarios
from authoring.decisions import review
from authoring.interview import export, resume, start
from authoring.model import generate, load_profile, require, unique

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
RUST = HERE / "rust"
DECIDER_MANIFEST = ROOT / "rsworkspace/crates/decider/trogon-decider/Cargo.toml"
TLA = ROOT / "tlaworkspace/checkout-payment"
NATIVE = HERE.parent / "native-atlas-inspector"
TLC = {
    "Guarded": "pass",
    "Silent": "pass",
    "Early": "violation Consistent",
    "Stale": "violation LegalStream",
    "Unfair": "violation liveness",
}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def inputs():
    sources = [
        ROOT / ".config/mise/tasks/tla/check",
        ROOT / ".config/mise/tasks/check/verification-checkout",
    ]
    for folder in (
        HERE,
        TLA,
        NATIVE,
        ROOT / "projects/scheduler-proof",
        ROOT / "rsworkspace/crates/decider",
        ROOT / "rsworkspace/crates/platform/trogon-nats",
    ):
        for path, dirs, files in os.walk(folder):
            dirs[:] = [
                d
                for d in dirs
                if not d.startswith(".") and d not in ("target", "__pycache__")
            ]
            sources.extend(
                Path(path) / f
                for f in files
                if f.endswith(
                    (
                        ".lean",
                        ".py",
                        ".rs",
                        ".lock",
                        ".toml",
                        ".json",
                        ".patch",
                        ".cfg",
                        ".tla",
                    )
                )
            )
    return {str(path.relative_to(ROOT)): sha(path) for path in sorted(sources)}


def run(*cmd, cwd=HERE, env=None):
    command_env = dict(os.environ) if env is None else dict(env)
    if sys.platform == "darwin" and not command_env.get("SDKROOT"):
        sdk = subprocess.run(
            ("xcrun", "--show-sdk-path"),
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        ).stdout.strip()
        if sdk:
            command_env["SDKROOT"] = sdk
    if sys.platform == "darwin" and cmd and cmd[0] == "cargo":
        # Homebrew's global CPPFLAGS can hide the SDK's standard C headers
        # from bundled C dependencies such as SQLite.
        command_env.pop("CPPFLAGS", None)
    return subprocess.run(
        cmd,
        cwd=cwd,
        env=command_env,
        check=True,
        stdout=subprocess.PIPE,
        text=True,
        timeout=1200,
    ).stdout


def build(cwd, target):
    lines = run(
        "cargo", "build", "--locked", "--message-format=json", "--bin", target, cwd=cwd
    )
    artifacts = [json.loads(line) for line in lines.splitlines()]
    (binary,) = [
        Path(a["executable"])
        for a in artifacts
        if a.get("reason") == "compiler-artifact"
        and a["target"]["name"] == target
        and a.get("executable")
    ]
    return binary.resolve(strict=True)


def compile_core(folder):
    """Compile the Decider-only fixture without optional transport features."""
    output = run(
        "cargo",
        "check",
        "--locked",
        "--no-default-features",
        "--bin",
        "checkout-verification",
        cwd=RUST,
    )
    (folder / "rust-core.log").write_text(output)
    return "cargo check --locked --no-default-features --bin checkout-verification"


def source_contract():
    """Resolve the fixture's Decider dependency to the original repository crate."""
    command = (
        "cargo",
        "metadata",
        "--locked",
        "--format-version",
        "1",
        "--manifest-path",
        str(RUST / "Cargo.toml"),
    )
    try:
        metadata = json.loads(run(*command, "--offline"))
    except subprocess.CalledProcessError:
        metadata = json.loads(run(*command))
    manifests = [
        Path(package["manifest_path"]).resolve()
        for package in metadata["packages"]
        if package.get("name") == "trogon-decider"
    ]
    require(
        manifests == [DECIDER_MANIFEST.resolve()],
        "Checkout must resolve trogon-decider from the original repository crate",
    )
    return str(DECIDER_MANIFEST.relative_to(ROOT))


def live_transport(folder):
    features = ["provider", "transport", "reference-provider"]
    if os.environ.get("CHECKOUT_POSTGRES_URL"):
        features.append("postgres")
    output = run(
        "cargo",
        "test",
        "--locked",
        "--features",
        ",".join(features),
        "--",
        "--nocapture",
        "--test-threads=1",
        cwd=RUST,
    )
    (folder / "rust.log").write_text(output)
    executed = re.findall(r"test ([\w:]+) \.\.\. ", output)
    required = {
        "tests::invalid_input_cannot_be_reported_as_a_refusal",
        "tests::reject_each_illegal_extension_of_every_legal_history",
        "tests::rejected_commands_preserve_the_replayed_state",
        "capture_requires_authorization_and_cannot_repeat",
        "decisions_are_fenced_to_the_replayed_order",
        "late_authorization_can_resolve_a_timeout_without_resending_the_request",
        "refusal_is_terminal_before_or_after_timeout",
        "invalid_terms_and_deadline_overflow_fail_closed",
        "modified_unsigned_wrong_attempt_and_malformed_replies_do_not_advance",
        "checkout_survives_conflict_rollback_and_lost_ack",
        "explicit_capture_and_authenticated_reply_are_required",
        "silence_never_invents_provider_success_or_retries",
        "exactly_the_published_one_byte_tags_round_trip_in_v1",
        "real_reference_provider_round_trip_is_idempotent",
    }
    require(
        required <= set(executed) and not re.search(r"\b[1-9]\d* ignored", output),
        "Incomplete Rust test execution",
    )
    (trace,) = re.findall(r"CHECKOUT_TRACE (\[.*?\])", output)
    observed = json.loads(trace)
    require(
        observed == ["Requested", "TimedOut", "Authorized", "Captured"],
        "Unexpected stored trace",
    )
    return executed, observed


def temporal(folder):
    configs = [str((TLA / (name + ".cfg")).relative_to(ROOT)) for name in TLC]
    output = run("mise", "run", "--skip-tools", "tla:check", *configs, cwd=ROOT)
    (folder / "tlc.log").write_text(output)
    for config, expected in zip(configs, TLC.values(), strict=True):
        require(
            len(
                re.findall(
                    r"^ok +"
                    + re.escape(config + ": " + expected)
                    + r" \([1-9][\d,]* distinct states found\)$",
                    output,
                    re.MULTILINE,
                )
            )
            == 1,
            f"Missing TLC outcome for {config}",
        )
    return TLC


def collect(folder, journal, trust):
    before = inputs()
    base = run("git", "rev-parse", "HEAD").strip()
    if journal is None:
        journal = folder / "interview.db"
        start(journal, load_profile(), {})
    transcript, profile = resume(journal)
    queue = review(journal, profile, int(time.time()), trust=trust)
    inspector = build(NATIVE, "trogon-atlas-inspect")
    with (folder / "authoring.log").open("w") as log:
        subprocess.run(
            [sys.executable, "-B", "-m", "unittest", "discover", "-v"],
            cwd=HERE,
            check=True,
            timeout=120,
            stdout=log,
            stderr=subprocess.STDOUT,
            env=dict(os.environ, VERIFY_NATIVE_ATLAS_INSPECTOR=str(inspector)),
        )
    results = (folder / "authoring.log").read_text()
    require(
        "Ran 0 tests" not in results and results.strip().endswith("OK"),
        "Skipped authoring controls",
    )
    export(folder / "atlas", profile, dict(queue, transcript=transcript), inspector)
    model = generate(profile)
    if profile == load_profile():
        require(
            model == load_profile(HERE / "authoring/model.json"),
            "Regenerate the checked-in scenarios",
        )
    decider_source = source_contract()
    rust_core = compile_core(folder)
    binary = build(RUST, "checkout-verification")
    rows = model["scenarios"]
    problems = scenarios.execute(binary, rows)
    (folder / "contradictions.json").write_text(json.dumps(problems, indent=2))
    require(
        not problems,
        f"Rust contradicts the proposed scenarios. See {folder / 'contradictions.json'}",
    )
    require(
        profile["states"] == load_profile()["states"]
        and profile["commands"] == load_profile()["commands"]
        and len(rows) == 30,
        "Unsupported source proof profile. Use scenarios.py for another Decider",
    )
    histories = scenarios.explore(profile)
    require(
        not scenarios.execute(binary, histories),
        "Rust differs on a reachable alternative history",
    )
    tests, trace = live_transport(folder)
    inventory = json.loads(run(binary, "--inventory"), object_pairs_hook=unique)
    table = proof.extract(RUST, folder / "checkout.llbc")
    require(
        inventory == {key: table[key] for key in ("decide", "evolve", "encode")},
        "Compiled trait results differ from LLBC",
    )
    (folder / "projection.json").write_text(json.dumps(table, indent=2))
    axioms = proof.prove(folder, profile, trace, table)
    controls = {
        name: proof.control(folder, profile, trace, name) for name in proof.CONTROLS
    }
    checks = temporal(folder)
    after = inputs()
    changed = sorted(
        k for k in before.keys() | after.keys() if before.get(k) != after.get(k)
    )
    require(
        not changed and run("git", "rev-parse", "HEAD").strip() == base,
        f"Inputs changed during verification {changed}",
    )
    require(
        resume(journal) == (transcript, profile)
        and review(journal, profile, int(time.time()), trust=trust) == queue,
        "Decisions changed or expired",
    )
    return {
        "base": base,
        "toolchain": {
            "rust": run("rustc", "--version").strip(),
            "lean": run("lean", "--version").strip(),
            "charon": json.loads(
                (ROOT / "projects/scheduler-proof/toolchain.json").read_text()
            )["charon_revision"],
        },
        "direct_inputs": before,
        "profile": queue["profile"],
        "decider_source": decider_source,
        "rust_core": rust_core,
        "decision_head": queue["head"],
        "scenarios": [r["id"] for r in rows],
        "history_cases": len(histories),
        "rust": tests,
        "trace": trace,
        "lean": axioms,
        "controls": controls,
        "tlc": checks,
        "questions": queue["issues"],
        "held": queue["held"],
        "assumptions": profile["assumptions"],
        "atlas_approval": queue["atlas_approval"],
        "limits": [
            "Trust the compiler, Charon, the restricted evaluator and native inspector.",
            "One ordered retained stream, atomic conditional append, faithful delivery and SQLite commits.",
            "Timers need scheduling fairness. No guarantee of an external response or real payment.",
            "Provider, broker, SQL and human approval implementations have execution evidence only.",
        ],
        "release_authorized": False,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--journal", type=Path, help="Existing private interview journal"
    )
    parser.add_argument(
        "--trust", type=Path, help="Operator supplied public key directory"
    )

    args = parser.parse_args()
    parent = HERE / ".evidence"
    parent.mkdir(mode=0o700, exist_ok=True)
    folder = Path(tempfile.mkdtemp(dir=parent, prefix="run-"))
    print(f"Evidence directory {folder}", flush=True)
    report = collect(folder, args.journal, args.trust)
    report["artifacts"] = {
        str(f.relative_to(folder)): sha(f)
        for f in sorted(folder.rglob("*"))
        if f.is_file()
    }
    (folder / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(
        f"{len(report['scenarios'])} scenarios, {report['history_cases']} reachable history cases, "
        f"{len(report['lean'])} Lean laws, {len(report['controls'])} compiled regressions, "
        f"{len(report['tlc'])} TLC configurations"
    )
    print(
        f"Release withheld. {len(report['held'])} scenarios need review. Native Atlas approval is absent."
    )


if __name__ == "__main__":
    main()
