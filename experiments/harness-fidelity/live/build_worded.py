"""Build isolated example binaries with descriptions from the pinned source trees."""

import argparse
import json
import os
import shutil
import subprocess
from contextlib import ExitStack
from pathlib import Path

from local_wording import generate, rust_string

WORKSPACE = Path(__file__).resolve().parents[3] / "rsworkspace"
FACTORIES = {"freehand": ["bash"], "pi": ["read", "bash", "edit", "write"]}


def example(main, style, module):
    """Reuse the stock command and replace just its tool factory."""
    entry = f"use trogonai_harness_{style}::{{STYLE_NAME, launch, open, reopen}};"
    if main.count(entry) != 1:
        raise ValueError("unexpected style entry point")
    params = ", ".join(f"wording::{name}()" for name in FACTORIES[style])
    return main.replace(
        entry,
        f"""use trogonai_harness_{style}::{{STYLE_NAME, launch_with_tools, open, reopen}};
use trogonai_harness_style::ToolWording;
#[path = {rust_string(str(module))}]
mod wording;

fn launch(deps: &EntryDeps) -> Result<trogonai_harness_{style}::Launch, impl std::fmt::Display> {{
    launch_with_tools(deps, |shape| trogonai_harness_{style}::tools_with_wording(shape, {params}))
}}""",
    )


def build(freehand, pi, user, output):
    output = output.absolute()
    generate(freehand, pi, user, output)
    command = ["cargo", "build", "--locked", "--message-format=json-render-diagnostics"]
    with ExitStack() as cleanup:
        for style in FACTORIES:
            package = f"trogonai-harness-{style}"
            crate = WORKSPACE / "crates/harness" / package
            main = (crate / "src/main.rs").read_text()
            source = example(main, style, output / f"{style}.rs")
            # Cargo discovers examples by filename. Link only the wrapper,
            # never the extracted text, and never replace an existing target.
            wrapper = output / f"worded-{style}.rs"
            with wrapper.open("x") as stream:
                stream.write(source)
            examples = crate / "examples"
            if not examples.exists():
                examples.mkdir()
                cleanup.callback(examples.rmdir)
            link = examples / wrapper.name
            link.symlink_to(wrapper)
            cleanup.callback(link.unlink)
            command.extend(["-p", package, "--example", wrapper.stem])
        result = subprocess.run(
            command, cwd=WORKSPACE, stdout=subprocess.PIPE, check=True
        )
        artifacts = {
            row["target"]["name"]: row["executable"]
            for line in result.stdout.splitlines()
            if (row := json.loads(line)).get("executable")
        }
        for style in FACTORIES:
            shutil.copy2(artifacts[f"worded-{style}"], output / f"trogonai-{style}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--freehand", type=Path, required=True)
    parser.add_argument("--pi", type=Path, required=True)
    parser.add_argument("--user", required=True)
    parser.add_argument("--output", type=Path, required=True)
    os.umask(0o077)
    build(**vars(parser.parse_args()))
