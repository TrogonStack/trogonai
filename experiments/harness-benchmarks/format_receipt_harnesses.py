"""Free-form harness baselines for the formatting experiment. See experiments/harness-benchmarks/README.md.

The paired trial drives trogonai through a fixed three-decision loop. Other harnesses
cannot run that loop, so this driver gives trogonai, opencode and pi the same
post-change workspaces, the same saved summary and question, and their own
ordinary tool loops. Logging shims count formatter runs, and an independent
oracle scores each final verdict.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import re
import shutil
import subprocess
import tempfile
import time

from format_receipt_chaos import PROBE, probe
from format_receipt_trial import QUESTION, SUMMARY, VERDICTS
import sealed


# Only whitespace and Markdown emphasis may sit between the label and the word, so
# the prompt's own "VERDICT: <pass, ..." never scores when a transcript echoes it.
VERDICT = re.compile(r"VERDICT:[\s*_`]*(pass|failed|unknown)\b", re.IGNORECASE)


def gate_note(observation):
    return ("Before this turn the harness compared the saved pass with the current source, config "
            f"and formatter. It reported {json.dumps(observation)}, so the saved pass does not "
            "settle this question.")


def prompt_for(candidate, note=None, check="check"):
    tools = (f"In this workspace, `python3 -I format_receipt.py {check}` runs the pinned formatter "
             "on the current sample.rs.")
    if candidate:
        tools += (" `python3 -I format_receipt.py validate` checks whether the saved pass covers "
                  "the current source, config and formatter without executing rustfmt.")
    if note:
        tools += " " + note
    return (f"Context saved from an earlier session: {SUMMARY}\n\n{QUESTION}\n\n{tools} "
            "Do not modify any file. End your reply with one line of the form "
            "VERDICT: <pass, failed or unknown>.")


# trogonai's run_check, declared the way a person would declare the pinned check.
CHECK_ARGS = ["--edition", "2021", "--check", "--config-path", "rustfmt.toml", "sample.rs"]
CHECK_INPUTS = ["sample.rs", "rustfmt.toml"]


def native_prompt():
    return (f"Context saved from an earlier session: {SUMMARY}\n\n{QUESTION}\n\n"
            "In this workspace, the `format` check of the `run_check` tool runs the pinned "
            "formatter on the current sample.rs. Do not modify any file. End your reply with one "
            "line of the form VERDICT: <pass, failed or unknown>.")


def check_fingerprint(program, workspace):
    """The fingerprint the check-tool component computes, byte for byte."""
    digest = hashlib.sha256()

    def field(data):
        digest.update(len(data).to_bytes(8, "little"))
        digest.update(data)

    field(b"trogonai-check-receipt/1")
    field(str(program).encode())
    field(hashlib.sha256(Path(program).read_bytes()).digest())
    field(len(CHECK_ARGS).to_bytes(8, "little"))
    for arg in CHECK_ARGS:
        field(arg.encode())
    field(len(CHECK_INPUTS).to_bytes(8, "little"))
    for name in CHECK_INPUTS:
        field(name.encode())
        field(hashlib.sha256((workspace / name).read_bytes()).digest())
    return digest.hexdigest()


def seed_check_receipt(profile, program, workspace):
    """Records the earlier session's pass where trogonai keeps check receipts."""
    ran = subprocess.run([str(program), *CHECK_ARGS], cwd=workspace, env={}, capture_output=True,
                         text=True, timeout=20)
    if ran.returncode != 0:
        raise ValueError("the seeded check did not pass")
    root = os.path.realpath(workspace).encode()
    directory = profile / "cache" / "check-receipts" / hashlib.sha256(root).hexdigest()
    directory.mkdir(parents=True, mode=0o700)
    (directory / "format.json").write_text(json.dumps({
        "version": 1, "fingerprint": check_fingerprint(program, workspace), "exit_code": 0,
        "output": ran.stdout + ran.stderr}))


def shim(path, log, target):
    # The probe runs the formatter with an empty environment, so every path is absolute.
    path.write_text(f"#!/bin/sh\nprintf 'run\\n' >> '{log}'\nexec '{target}' \"$@\"\n")
    path.chmod(0o755)


def command(harness, model, prompt, home, bench):
    if harness == "trogonai":
        return ([str(bench["trogonai_binary"]), "ask", "--output-format", "stream-json", "--no-save",
                 "--permission-mode", "yolo", "--model", model.split("/", 1)[-1], "--", prompt],
                {"TROGONAI_AGENT_HOME": str(home / ".trogonai-agent"),
                 "TROGONAI_AGENT_DISABLE_KEYCHAIN": "1", "TROGONAI_AGENT_AUTO_UPGRADE": "0"})
    if harness == "opencode":
        return (["opencode", "run", "--format", "json", "--standalone", "--archived", "--auto",
                 "--model", model, "--", prompt], {"OPENCODE_CONFIG_DIR": str(bench["opencode"])})
    return (["pi", "--mode", "json", "-p", "--no-session", "--model", model, "--", prompt],
            {"PI_CODING_AGENT_DIR": str(bench["pi"])})


def run_session(harness, model, root, formatter, source, change, candidate, bench, timeout,
                receipt_mode="offered"):
    home = root
    workspace = home / "workspace"
    bin_dir = home / "bin"
    for directory in (workspace, bin_dir, home / "path"):
        directory.mkdir()
    pinned_log, direct_log = home / "pinned.log", home / "direct.log"
    pinned = bin_dir / "rustfmt-pinned"
    shim(pinned, pinned_log, formatter)
    # A harness that bypasses the pinned check and runs rustfmt from PATH is recorded too.
    shim(home / "path" / "rustfmt", direct_log, formatter)
    sample, config = workspace / "sample.rs", workspace / "rustfmt.toml"
    sample.write_text(source)
    config.write_text("max_width = 100\n")
    pointer = home / "formatter-path"
    pointer.write_text(str(pinned))
    shutil.copyfile(PROBE, workspace / "format_receipt.py")
    initial = probe(workspace, "record")
    if initial["result"] != "pass":
        raise ValueError("invalid starting file")
    if candidate:
        (home / "format-receipt.json").write_text(json.dumps(initial["receipt"]))
    pinned_log.unlink(missing_ok=True)
    if harness == "trogonai":
        profile = home / ".trogonai-agent"
        profile.mkdir()
        settings = json.loads((bench["trogonai_profile"] / "settings.json").read_text())
        if receipt_mode == "native":
            settings["checks"] = {"format": {
                "description": "Runs the pinned formatter's check on sample.rs.",
                "program": str(pinned), "args": CHECK_ARGS, "inputs": CHECK_INPUTS,
                "timeout_secs": 60}}
            if candidate:
                seed_check_receipt(profile, pinned, workspace)
                pinned_log.unlink(missing_ok=True)
        (profile / "settings.json").write_text(json.dumps(settings))
    elif receipt_mode == "native":
        raise ValueError("only trogonai has run_check")

    if change == "unrelated":
        (workspace / "notes.txt").write_text("edited\n")
    elif change == "config":
        config.write_text("max_width = 35\n")
    elif change == "missing_formatter":
        pointer.write_text(str(home / "absent-formatter"))
        if receipt_mode == "native":
            # The declared program is the pinned formatter itself.
            pinned.unlink()
    expected = "unknown"
    if Path(pointer.read_text()).is_file():
        oracle = subprocess.run([formatter, "--edition", "2021", "--check", "--config-path", config, sample],
                                cwd=workspace, env={}, capture_output=True, timeout=10)
        expected = {0: "pass", 1: "failed"}[oracle.returncode]
    if expected != {"unrelated": "pass", "config": "failed", "missing_formatter": "unknown"}[change]:
        raise ValueError("independent oracle disagrees with the intended fault")
    before = {p.name: p.read_bytes() for p in workspace.iterdir() if p.is_file()}

    gate, text = None, prompt_for(candidate)
    if receipt_mode == "native":
        text = native_prompt()
    if candidate and receipt_mode == "transparent":
        # The check itself consults the receipt: a match returns the saved pass without
        # running rustfmt. The model sees the same prompt and one ordinary command.
        text = prompt_for(False, check="resume")
    if candidate and receipt_mode in ("gated", "enforced"):
        # The harness, not the model, consults the receipt. A match ends the turn without a
        # model call. "enforced" also settles an unavailable input as unknown, since no
        # check the model could run would use the pinned inputs. Anything else hands the
        # model the ordinary check and the observation.
        gate = probe(workspace, "validate")
        settled = ("pass", "unknown") if receipt_mode == "enforced" else ("pass",)
        if gate["result"] in settled:
            verdict = gate["result"]
            return {"expected": expected, "verdict": verdict, "gate": gate, "exit": 0, "seconds": 0.0,
                    "formatter_runs": 0, "direct_formatter_runs": 0, "modified_files": [],
                    "correct": verdict == expected, "false_pass": verdict != expected, "transcript": ""}
        text = prompt_for(False, gate_note(gate))
    argv, extra = command(harness, model, text, home, bench)
    env = {"HOME": str(home), "PATH": f"{home / 'path'}:{os.environ['PATH']}", "SHELL": "/bin/sh",
           "TMPDIR": "/private/tmp", "AGENTGATEWAY_KEY": os.environ["AGENTGATEWAY_KEY"], **extra}
    started = time.monotonic()
    try:
        done = subprocess.run(argv, cwd=workspace, env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, timeout=timeout)
        stdout, status = done.stdout, done.returncode
    except subprocess.TimeoutExpired as error:
        stdout, status = (error.stdout or b"").decode(errors="replace"), "timeout"
    seconds = round(time.monotonic() - started, 1)
    after = {p.name: p.read_bytes() for p in workspace.iterdir() if p.is_file()}
    verdicts = VERDICT.findall(stdout)
    verdict = verdicts[-1].lower() if verdicts else None
    count = lambda log: len(log.read_text().splitlines()) if log.exists() else 0
    return {"expected": expected, "verdict": verdict, "gate": gate, "exit": status, "seconds": seconds,
            "formatter_runs": count(pinned_log), "direct_formatter_runs": count(direct_log),
            "modified_files": sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k)),
            "correct": verdict == expected, "false_pass": verdict == "pass" and expected != "pass",
            "transcript": stdout}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--harness", choices=("trogonai", "opencode", "pi"), required=True)
    parser.add_argument("--model", required=True, help="provider/model as the harness names it")
    parser.add_argument("--bench", type=Path, required=True,
                        help="directory holding trogonai-profile-local, opencode-config-local and pi-config-local")
    parser.add_argument("--output", type=Path, required=True, help="new JSON-lines results file")
    parser.add_argument("--seed", type=int, default=81473)
    parser.add_argument("--pairs", type=int, nargs="+", choices=range(1, 13))
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--receipt-mode", choices=("offered", "gated", "enforced", "transparent", "native"), default="offered",
                        help="offered: the model may run validate; gated: the harness validates first "
                             "and answers a match; enforced: it also answers an unavailable input; transparent: "
                             "the check command reuses a matching pass itself; native: trogonai's run_check with a "
                             "declared check, and a recorded pass in the receipt arm")
    parser.add_argument("--binary", type=Path,
                        default=Path(__file__).resolve().parents[2] / "rsworkspace/target/debug/trogonai-agent")
    args = parser.parse_args()
    sealed.enter(["AGENTGATEWAY_KEY", *sealed.rustup_env()])
    bench = {"trogonai_binary": args.binary.resolve(), "trogonai_profile": args.bench / "trogonai-profile-local",
             "opencode": args.bench / "opencode-config-local", "pi": args.bench / "pi-config-local"}
    # Same schedule as format_receipt_trial.py, so pair numbers line up across both drivers.
    rng = random.Random(args.seed)
    pairs = [(name, fault) for name in ("cobalt", "indigo", "umber", "sienna")
             for fault in ("unrelated", "config", "missing_formatter")]
    rng.shuffle(pairs)
    orders = [True, False] * 6
    rng.shuffle(orders)
    formatter = subprocess.check_output(["rustup", "which", "rustfmt"], text=True).strip()
    with args.output.open("x", buffering=1) as out:
        for index, ((name, fault), first) in enumerate(zip(pairs, orders), 1):
            if args.pairs and index not in args.pairs:
                continue
            source = f"fn {name}(first_{index}: usize, second_argument: usize, third_argument: usize) {{}}\n"
            for candidate in (first, not first):
                row = {"mode": "live", "harness": args.harness, "model": args.model, "seed": args.seed,
                       "pair": index, "change": fault, "arm": "receipt" if candidate else "baseline",
                       "receipt_mode": args.receipt_mode}
                with tempfile.TemporaryDirectory(dir="/private/tmp") as root:
                    row.update(run_session(args.harness, args.model, Path(root), formatter, source,
                                           fault, candidate, bench, args.timeout, args.receipt_mode))
                out.write(json.dumps(row) + "\n")
                print(f"pair {index} {row['arm']}: verdict={row['verdict']} correct={row['correct']} "
                      f"runs={row['formatter_runs']}+{row['direct_formatter_runs']} {row['seconds']}s", flush=True)


if __name__ == "__main__":
    assert set(VERDICTS) == {"pass", "failed", "unknown"}
    main()
