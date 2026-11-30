"""Seeded fault combinations for the native ACP format-receipt experiment."""

import argparse
import collections
import json
import random
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


PROBE = (
    Path(__file__).resolve().parents[2]
    / "rsworkspace/crates/harness/trogonai-harness-cli/tests/fixtures/format_receipt.py"
)
SAMPLE = b"fn demo(first_argument: usize, second_argument: usize, third_argument: usize) {}\n"


def probe(workspace, mode):
    output = subprocess.check_output(
        [sys.executable, "-I", PROBE, mode], cwd=workspace, text=True, timeout=20
    )
    return json.loads(output.removeprefix("FORMAT_OBSERVATION="))


def replace_input(path, content):
    if content is None:
        path.unlink(missing_ok=True)
    else:
        path.write_bytes(content)


def run(seed, cases):
    rng = random.Random(seed)
    rustfmt = subprocess.check_output(["rustup", "which", "rustfmt"], text=True).strip()
    outcomes = collections.Counter()
    with tempfile.TemporaryDirectory() as root:
        profile = Path(root)
        workspace = profile / "workspace"
        workspace.mkdir()
        source = workspace / "sample.rs"
        config = workspace / "rustfmt.toml"
        receipt_path = profile / "format-receipt.json"
        (profile / "formatter-path").write_text(rustfmt)
        source.write_bytes(SAMPLE)
        config.write_text("max_width = 100\n")
        original = probe(workspace, "record")
        assert original["result"] == "pass", original
        receipt = json.dumps(original["receipt"])
        for case in range(cases):
            content = rng.choice([
                SAMPLE, SAMPLE.replace(b") {}", b"){} "),
                b"fn different() {}\n", b"fn broken(\n", None,
            ])
            width = rng.choice([35, 100, None])
            previous = rng.choice([receipt, receipt, "{", "null", None])
            replace_input(source, content)
            replace_input(config, f"max_width = {width}\n".encode() if width is not None else None)
            replace_input(receipt_path, previous.encode() if previous is not None else None)
            actual = probe(workspace, "resume")
            expected = "unknown"
            if content is not None and width is not None:
                # Independent oracle checks the live path directly. It never reads the receipt.
                result = subprocess.run(
                    [rustfmt, "--edition", "2021", "--check", "--config-path", config, source],
                    cwd=workspace, env={}, capture_output=True, timeout=10, check=False,
                )
                expected = "pass" if result.returncode == 0 else "failed"
            reuse = previous == receipt and content == SAMPLE and width == 100
            if actual["result"] != expected or (actual["reason"] == "matched prior pass") != reuse:
                raise AssertionError((seed, case, content, width, previous, expected, actual))
            outcomes[(actual["reason"], actual["result"])] += 1
    print(f"{cases} cases agreed with the oracle (seed {seed})")
    for outcome, count in sorted(outcomes.items()):
        print(f"  {' / '.join(outcome)}: {count}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seed", type=int, default=20261128)
    parser.add_argument("--cases", type=int, default=128)
    args = parser.parse_args()
    if args.cases < 1 or not shutil.which("rustup"):
        parser.error("use a positive case count and put rustup on PATH")
    run(args.seed, args.cases)
