"""Compare generic and case-specific feedback on a fixed Rust repair checkpoint."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from verify import compile_cases, completion_contract

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(HERE.parent / "invoice-pilot"))
from run import digest, live_provider, provider, sealed, tool_call, write_json

ORIGINAL = ROOT / "rsworkspace/crates/harness/trogonai-harness-acp/src/sessions.rs"
PROMPT = ("Repair calendar.rs so pub const fn days_in_month(year: u32, month: u32) -> u32 returns "
          "the length of every valid Gregorian month (1 to 12). Preserve the signature. Read the file "
          "and edit it with the workspace file tools. The host checks your work when you finish.")
FIRST_CLAIM = {"content": "The current implementation is ready for verification."}


def sources():
    module = ORIGINAL.read_text()
    start = module.index("const fn is_leap_year(")
    end = module.index("/// Formats a millisecond Unix timestamp", start)
    reference = module[start:end].replace("const fn days_in_month(", "pub const fn days_in_month(")
    return reference, {
        "century": reference.replace("year.is_multiple_of(400)", "true"),
        "september": reference.replace("1 | 3 | 5 | 7 | 8 | 10 | 12", "1 | 3 | 5 | 7 | 8 | 9 | 10 | 12")
                              .replace("4 | 6 | 9 | 11", "4 | 6 | 11"),
    }


def scripted(req, reference):
    results = [m for m in req["messages"] if m["role"] == "tool"]
    if not results:
        return tool_call("read_file", {"path": "calendar.rs"}, 1)
    if len(results) == 1:
        return tool_call("write_file", {"path": "calendar.rs", "content": reference}, 2)
    return {"content": "Finished."}


def trial(home, binary, components, rustc, live, fault, feedback, repeat, seed, reference):
    work = home / "workspace"
    profile = home / ".trogonai-agent"
    work.mkdir(parents=True)
    profile.mkdir()
    path = work / "calendar.rs"
    path.write_text(seed)
    checks = home / "checks.jsonl"
    checks.touch()
    config = home / "checker.json"
    write_json(config, {"rustc": str(rustc), "feedback": feedback, "log": str(checks)})
    contract = home / "contract.json"
    write_json(contract, completion_contract([str(config)]))
    model = live["model"] if live else "controlled"
    with provider(reference, live, scripted, FIRST_CLAIM) as (url, key, requests, errors, statuses):
        write_json(profile / "settings.json", {"provider": "pilot", "models": {"pilot": model},
                   "providers": {"pilot": {"protocol": "openai-chat-completions", "base_url": url,
                   "auth": {"type": "bearer", "env": "PILOT_RELAY_KEY"}, "tool_choice_mode": "send",
                   "system_messages": "single"}}, "context": False, "session_titles": False,
                   "permission_mode": "ask", "permission": {"*": "deny", "read_file": "allow",
                   "edit_file": "allow", "write_file": "allow"}})
        env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "SHELL": "/bin/sh", "NO_PROXY": "127.0.0.1",
               "PILOT_RELAY_KEY": key, "TROGONAI_AGENT_DISABLE_KEYCHAIN": "1", "TROGONAI_AGENT_AUTO_UPGRADE": "0",
               "TROGONAI_AGENT_TOOL_COMPONENTS": str(components),
               "TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT": str(components / "trogonai-contract-checker.wasm")}
        proc = subprocess.run([binary, "ask", "--json", "--no-save", "--max-duration", "180",
                               "--config", "max_agent_steps=10", "--contract", contract, "--", PROMPT],
                              cwd=work, env=env, capture_output=True, text=True, timeout=215)
    events = [json.loads(line) for line in checks.read_text().splitlines()]
    seed_hash = digest(seed.encode())
    if not events or (events[0]["verdict"], events[0]["source_sha256"]) != ("wrong_value", seed_hash):
        raise RuntimeError(f"invalid starting checkpoint: {events[:1]} {proc.stderr[-400:]}")
    if errors or proc.returncode not in (0, 1, 6, 7, 124):
        raise RuntimeError(f"run failed: {errors}, exit={proc.returncode}: {proc.stderr[-400:]}")
    source = path.read_text() if path.is_file() else None
    held_out = compile_cases(source.encode(), rustc, full_cycle=True)["verdict"] if source is not None else "missing_source"
    final_hash = digest(source.encode()) if source is not None else None
    passed = events[-1]["verdict"] == "passed" and events[-1]["source_sha256"] == final_hash
    if proc.returncode == 0 and not passed:
        raise RuntimeError("successful exit lacks a passing check of the final file")
    outcome = "unresolved"
    if proc.returncode == 0:
        outcome = "verified_repair" if held_out == "passed" else "unsupported_acceptance"
    run = json.loads(proc.stdout.splitlines()[-1])
    return {"repeat": repeat, "fault": fault, "feedback": feedback, "model": model,
            "seed_sha256": seed_hash, "checks": events, "final_source": source, "full_cycle": held_out,
            "outcome": outcome, "exit": proc.returncode, "requests_after_checkpoint": len(requests)-1,
            "tool_calls": [t["name"] for t in run.get("tool_calls", [])], "upstream_errors": statuses}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", type=Path)
    parser.add_argument("--model")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--binary", type=Path, default=ROOT / "rsworkspace/target/debug/trogonai-agent")
    parser.add_argument("--components", type=Path, default=ROOT / "rsworkspace/target/components")
    parser.add_argument("--rustc", type=Path, required=True, help="absolute path to the installed compiler, not a rustup shim")
    args = parser.parse_args()
    if bool(args.profile) != bool(args.model) or args.repeats < 1:
        parser.error("supply a profile and model together and a positive repeat count")
    args.profile = sealed.enter(settings=args.profile)
    rustc = args.rustc.resolve()
    live = live_provider(args.profile, args.model, parser)
    reference, seeds = sources()
    preflight = compile_cases(reference.encode(), rustc, full_cycle=True)
    if preflight["verdict"] != "passed":
        parser.error(f"the checkout's reference implementation failed the full calendar cycle: {preflight}")
    with tempfile.TemporaryDirectory(prefix="harness-calendar-") as tmp:
        root = Path(tmp).resolve()
        binary = shutil.copy2(args.binary, root / "trogonai-agent")
        binary_hash = digest(Path(binary).read_bytes())
        for i in range(args.repeats):
            for j, (fault, seed) in enumerate(seeds.items()):
                arms = ("notice", "case") if (i+j) % 2 == 0 else ("case", "notice")
                for feedback in arms:
                    home = root / "trial"
                    row = trial(home, binary, args.components.resolve(), rustc, live, fault, feedback,
                                i+1, seed, reference)
                    row["binary_sha256"] = binary_hash
                    print(json.dumps(row, separators=(",", ":")), flush=True)
                    if not live and row["outcome"] != "verified_repair":
                        raise RuntimeError("scripted repair failed")
                    shutil.rmtree(home)


if __name__ == "__main__":
    main()
