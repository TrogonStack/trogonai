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
WIRE = Path("crates/scheduler/trogonai-scheduler-proto")
CODEC_TRAITS = Path("crates/decider/trogon-decider-codec")
DECIDE = DOMAIN / "src/commands/resume_schedule.rs"
EVOLVE = DOMAIN / "src/commands/state.rs"
DECIDER = Path("crates/decider/trogon-decider")
ENGINE = Path("crates/decider/trogon-decider-engine")
ADMISSION = ENGINE / "src/decider_state.rs"
EVALUATE = ENGINE / "src/decision.rs"
CRATES = (DOMAIN, WIRE, CODEC_TRAITS, DECIDER, ENGINE, Path("crates/platform/trogonai-base-proto"))
SNAPSHOT_TREES = (*CRATES, Path(".cargo"))
EXCLUDED = {".git", "target"}
ENCODER = WIRE / "src/gen/trogonai.scheduler.schedules.v1.schedule_resumed.rs"


# The domain LLBC calls into the generic Decider library through opaque methods.
# Bind each trusted behavior to its reviewed, whitespace-normalized Rust definition.
ADMISSION_CONTRACTS = (
    (ADMISSION, "fn terminal_reason", "supply the original state to the domain rule inside TerminalCheck",
     "e85b5e07adb0e33700223912774f1d8cbcd31669a656a576d59f6e644761f2c9"),
    (ADMISSION, "impl<S> Deref for TerminalCheck", "borrow the state supplied for classification",
     "8a8fed55001d3322a6888b52491fa49ed22ac7fca6431e8c5cbd3a9e58b4ade6"),
    (ADMISSION, "fn try_new", "restrict construction to the crate and return the terminal reason or a checked borrow",
     "4032f465ac0a100c20513b8a36bd89e0b5750c0ce854ec7830a50201be25aae9"),
    (ADMISSION, "impl<S> Deref for Active", "borrow the original checked state",
     "e531b5544bba37b93eec67b3c10b1a28ddbe463628b72425060f365baf1f2abc"),
    (EVALUATE, "fn evaluate_decision", "check admission once and return the original state and reason on denial",
     "77b9cbb5dafdfd7ed2193c3dd9a68127689300144ca04ee804d9800cbcd351bd"),
)


def check_admission(workspace):
    for path, item, contract, expected in ADMISSION_CONTRACTS:
        source = (workspace / path).read_text()
        pattern = rf"^([ \t]*)(?:pub(?:\(crate\))? )?{re.escape(item)}[<(][^;{{]*\{{.*?^\1\}}$"
        definitions = list(re.finditer(pattern, source, re.MULTILINE | re.DOTALL))
        if len(definitions) != 1:
            raise ValueError(f"Expected one {item} definition in {path}")
        normalized = " ".join(definitions[0].group().split())
        if hashlib.sha256(normalized.encode()).hexdigest() != expected:
            raise ValueError(f"Review changed {item} in {path}. Expected it to {contract}")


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
        args += ["--opaque", "trogonai_scheduler_proto::gen", "--include", "trogon_decider_codec::protobuf::event_type"]
        for item in ("ScheduleResumed", "_::write_to", "_::FULL_NAME",
                     "__buffa::oneof::schedule_event::Event", "__buffa::oneof::schedule_event::_::from",
                     "__buffa::oneof::schedule::Kind", "__buffa::oneof::schedule_status::Kind"):
            args += ["--include", f"{PROTO}::{item}"]
    env = dict(os.environ, RUSTUP_TOOLCHAIN=RUST, CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0")
    subprocess.run([*args, "--", *cargo], cwd=workspace, env=env, check=True, timeout=900)


def mutation(path, control):
    text = path.read_text()
    if control in ("admitDeleted", "acceptDeleted") and path.name == EVOLVE.name:
        old = "Lifecycle::Deleted => Some(ScheduleTerminalReason::Removed)"
        new = "Lifecycle::Deleted => None"
    elif control == "acceptDeleted":
        old = "if state.is_completed() {"
        new = "if state.is_completed() && state.lifecycle() == Lifecycle::PresentDisabled {"
    elif control == "reviveDeleted":
        old = """Some(ScheduleEventCase::ScheduleResumed(_)) => {
                if current_state == Lifecycle::Deleted {
                    Lifecycle::Deleted"""
        new = old.rsplit("::", 1)[0] + "::PresentEnabled"
    elif control == "rejectAll":
        old, new = "self.0.completed == Some(true)", "true"
    elif control == "wrongField":
        old, new = "put_string_field(1u32,", "put_string_field(2u32,"
    else:
        raise ValueError(control)
    if text.count(old) != 1:
        raise ValueError(f"Expected one mutation site for {control}")
    return text.replace(old, new)
