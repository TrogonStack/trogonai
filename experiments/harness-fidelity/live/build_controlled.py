"""Compile examples from the real entry points with fixture host inputs."""

import argparse
import json
import os
import shutil
import subprocess
from contextlib import ExitStack
from pathlib import Path

WORKSPACE = Path(__file__).resolve().parents[3] / "rsworkspace"
HOST = Path(__file__).resolve().with_name("native_controls.rs")


def example(main):
    edits = {
        "use std::io::Write;": f"""#[path = {json.dumps(str(HOST))}]
mod fixture;
use std::io::Write;""",
        "STYLE_NAME, launch, open, reopen": "STYLE_NAME, launch_with_bash, open, reopen",
        "let mut err = std::io::stderr().lock();": """let Some((bytes, leaf)) = fixture::inputs() else {
        return ExitCode::from(2);
    };
    let mut err = std::io::stderr().lock();""",
        "PromptCommand::parse(std::env::args().skip(1))": "PromptCommand::parse(std::env::args().skip(3))",
        "Machine::open().and_then(EntryDeps::open)": """Machine::open().and_then(|mut machine| {
        machine.entropy = std::sync::Arc::new(fixture::SessionEntropy {
            source: machine.entropy, bytes, used: std::sync::atomic::AtomicBool::new(false)
        });
        EntryDeps::open(machine)
    })""",
        "match launch(&deps)": """match launch_with_bash(&deps, |bash| {
        bash.with_command_timer(fixture::stopwatch).with_preferred_recovery_name(leaf)
    })""",
    }
    for previous, replacement in edits.items():
        if main.count(previous) != 1:
            raise ValueError("unexpected style entry point")
        main = main.replace(previous, replacement)
    return main


def build(output):
    output = output.absolute()
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    command = ["cargo", "build", "--locked", "--message-format=json-render-diagnostics"]
    with ExitStack() as cleanup:
        for style in ("freehand", "pi"):
            package = f"trogonai-harness-{style}"
            crate = WORKSPACE / "crates/harness" / package
            source = example((crate / "src/main.rs").read_text())
            examples = crate / "examples"
            if not examples.exists():
                examples.mkdir()
                cleanup.callback(examples.rmdir)
            wrapper = examples / f"controlled-{style}.rs"
            with wrapper.open("x") as stream:
                cleanup.callback(wrapper.unlink)
                stream.write(source)
            command.extend(["-p", package, "--example", wrapper.stem])
        result = subprocess.run(
            command, cwd=WORKSPACE, stdout=subprocess.PIPE, check=True
        )
        artifacts = {
            row["target"]["name"]: row["executable"]
            for line in result.stdout.splitlines()
            if (row := json.loads(line)).get("executable")
        }
        for style in ("freehand", "pi"):
            shutil.copy2(
                artifacts[f"controlled-{style}"], output / f"controlled-{style}"
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    os.umask(0o077)
    build(parser.parse_args().output)
