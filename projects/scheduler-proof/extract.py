"""Compile the original crates and mutation controls in a disposable Cargo workspace."""
import hashlib
import os
import re
import shutil
import subprocess
from pathlib import Path

from llbc import PROTO
from setup import HERE, RUST

REPO = HERE.parents[1]
WORKSPACE = REPO / "rsworkspace"
DOMAIN = Path("crates/scheduler/trogon-scheduler-domain")
WIRE = Path("crates/platform/trogonai-proto")
DECIDE = DOMAIN / "src/commands/resume_schedule.rs"
EVOLVE = DOMAIN / "src/commands/state.rs"
DECIDER = Path("crates/decider/trogon-decider")
ADMISSION = DECIDER / "src/decider_state.rs"
EVALUATE = DECIDER / "src/decision.rs"
CRATES = (DOMAIN, WIRE, DECIDER)
SNAPSHOT_TREES = (*CRATES, Path(".cargo"))
EXCLUDED = {".git", "target"}
ENCODER = WIRE / "src/gen/trogonai.scheduler.schedules.v1.schedule_resumed.rs"


# The domain LLBC calls into the generic Decider library through opaque methods.
# Bind each trusted behavior to its reviewed, whitespace-normalized Rust definition.
ADMISSION_CONTRACTS = (
    (ADMISSION, "try_new", "return a TerminalError with the existing outcome or wrap the active state",
     "6527652563f3e0f76d0c7b20d6dced7a2f3bb294f122733c9e02412871a33ca3"),
    (ADMISSION, "deref", "borrow the original checked state",
     "4674edcdd39cdbff4ea6197a7ed21010aa7eecefecacbe50d39a806e2ad242f9"),
    (EVALUATE, "evaluate_decision", "check admission once before deciding and handling the decision",
     "16a99417814a73ae2f01c1d5a4a2f1b75f798c4fd405446921653911ffe2e45b"),
)


def check_admission(workspace):
    for path, method, contract, expected in ADMISSION_CONTRACTS:
        source = (workspace / path).read_text()
        pattern = rf"^([ \t]*)(?:pub )?fn {method}[<(].*?^\1\}}$"
        definitions = list(re.finditer(pattern, source, re.MULTILINE | re.DOTALL))
        if len(definitions) != 1:
            raise ValueError(f"Expected one {method} definition in {path}")
        normalized = " ".join(definitions[0].group().split())
        if hashlib.sha256(normalized.encode()).hexdigest() != expected:
            raise ValueError(f"Review changed {method} in {path}. Expected it to {contract}")


def prepare(workspace):
    # Keep Cargo's relative paths while isolating the crates and configuration it uses.
    trees = [WORKSPACE / tree for tree in SNAPSHOT_TREES]
    parents = {parent for tree in trees for parent in tree.parents}

    def mirror(source, dest):
        dest.mkdir()
        for path in source.iterdir():
            if path.name in EXCLUDED:
                continue
            target = dest / path.name
            if path in trees:
                shutil.copytree(path, target, ignore=shutil.ignore_patterns(*EXCLUDED))
            elif path in parents:
                mirror(path, target)
            elif path.is_file():
                shutil.copyfile(path, target)
            else:
                target.symlink_to(path, target_is_directory=True)

    mirror(WORKSPACE, workspace)


def extract(tools, workspace, crate, output):
    args = [tools / "charon", "cargo", "--preset=aeneas", "--sysroot", "default",
            "--error-on-warnings", "--dest-file", output]
    cargo = ["--locked", "--lib", "-p", crate.name]
    if crate == WIRE:
        cargo += ["--no-default-features", "--features", "schedules"]
        args += ["--opaque", "trogonai_proto::gen"]
        for item in ("ScheduleResumed", "_::write_to", "_::FULL_NAME",
                     "__buffa::oneof::schedule_event::Event", "__buffa::oneof::schedule_event::_::from",
                     "__buffa::oneof::schedule::Kind", "__buffa::oneof::schedule_status::Kind"):
            args += ["--include", f"{PROTO}::{item}"]
    env = dict(os.environ, RUSTUP_TOOLCHAIN=RUST, CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0")
    subprocess.run([*args, "--", *cargo], cwd=workspace, env=env, check=True, timeout=900)


def mutation(path, control):
    text = path.read_text()
    if control in ("admitDeleted", "acceptDeleted") and path.name == EVOLVE.name:
        old = """(self.state == Some(EnumValue::from(state_v1::StateValue::STATE_VALUE_DELETED)))
            .then_some(&ScheduleOutcome::Removed)"""
        new = "None"
    elif control == "acceptDeleted":
        old = "Some(state_v1::StateValue::STATE_VALUE_PRESENT_DISABLED) => {"
        new = "Some(state_v1::StateValue::STATE_VALUE_PRESENT_DISABLED | state_v1::StateValue::STATE_VALUE_DELETED) => {"
    elif control == "reviveDeleted":
        old = """Some(ScheduleEventCase::ScheduleResumed(_)) => {
            if current_state == state_v1::StateValue::STATE_VALUE_DELETED {
                state_v1::StateValue::STATE_VALUE_DELETED"""
        new = old.rsplit("::", 1)[0] + "::STATE_VALUE_PRESENT_ENABLED"
    elif control == "rejectAll":
        old, new = "if state.completed == Some(true)", "if true"
    elif control == "wrongField":
        old, new = "put_string_field(1u32,", "put_string_field(2u32,"
    else:
        raise ValueError(control)
    if text.count(old) != 1:
        raise ValueError(f"Expected one mutation site for {control}")
    return text.replace(old, new)
