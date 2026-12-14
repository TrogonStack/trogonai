"""Compile the original crates and one-change controls in a disposable Cargo workspace."""
import os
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
CRATES = (DOMAIN, WIRE, Path("crates/decider/trogon-decider"))
SNAPSHOT_TREES = (*CRATES, Path(".cargo"))
EXCLUDED = {".git", "target"}
ENCODER = WIRE / "src/gen/trogonai.scheduler.schedules.v1.schedule_resumed.rs"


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
    if control == "acceptDeleted":
        old = "Err(ResumeScheduleError::ScheduleDeleted { id: command.id.clone() })"
        start = text.index("Ok(Decision::event(")
        new = text[start:text.index("\n            }", start)]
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
