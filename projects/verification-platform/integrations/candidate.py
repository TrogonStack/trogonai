"""Run the local Harness and replay the candidate through Scheduler's Rust tests."""

import difflib
import hmac
import json
import re
import secrets
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

from local import (
    BIN,
    ROOT,
    RUST,
    digest,
    encode,
    environment,
    read,
    ref,
    require,
    run,
    save,
    write,
)

sys.path.insert(0, str(ROOT / "projects/scheduler-proof"))
try:
    from extract import ADMISSION, DECIDE, EVALUATE, EVOLVE, mutation, prepare
finally:
    sys.path.pop(0)

SOURCE = RUST / DECIDE
STATE = RUST / EVOLVE
INPUT = SOURCE.relative_to(ROOT)
TESTS = SOURCE.with_suffix("") / "tests.rs"
COMPONENTS = RUST / "target/components"
PROVIDER = "scripted-loopback"
MODEL = "local/scheduler"
TEST = ["cargo", "test", "--locked", "--offline", "-p", "trogon-scheduler-domain",
        "--lib", "resume_schedule::tests", "--", "--test-threads=1"]
REMOVED = "given_when_then_rejects_resuming_deleted_jobs"
REPLAYED = "deleted_schedule_stays_deleted_across_replayed_creation_pause_and_resume"
PAUSED = "given_when_then_supports_resume_job_decider"
CONTRACT = {"id": "scheduler-resume", "goal": "Restore the reviewed ResumeSchedule decision for admitted states.",
            "checks": [{"id": "exact-source", "run": ["cmp", "approved.rs", "resume_schedule.rs"],
                        "timeout_secs": 10}],
            "protect": ["approved.rs"], "max_attempts": 1}
PROFILE = {"provider": PROVIDER, "model": MODEL, "contract": CONTRACT, "tool": "write_file",
           "path": "resume_schedule.rs", "controls": ["acceptDeleted", "admitDeleted"], "test": TEST}


def identity(revision):
    require(re.fullmatch(r"[0-9a-f]{40,64}", revision), "invalid Git revision")
    tree = run(["git", "rev-parse", revision + "^{tree}"]).decode().strip()
    for path in (SOURCE, TESTS, STATE, RUST / ADMISSION, RUST / EVALUATE):
        require(path.read_bytes() == run(["git", "show", f"{revision}:{path.relative_to(ROOT)}"]),
                "checkout differs from the pinned Scheduler inputs")
    return {"revision": revision, "tree": tree, "path": str(INPUT), "resume_digest": digest(SOURCE.read_bytes()),
            "state_digest": digest(STATE.read_bytes()), "test_digest": digest(TESTS.read_bytes()), "recipe": TEST}


def scope(project, design_ref, source):
    return {"project": project, "design_ref": design_ref, "profile_ref": ref(PROFILE),
            "base_ref": ref({"original": source, "acceptDeleted": digest(mutation(SOURCE, "acceptDeleted").encode()),
                             "admitDeleted": digest(mutation(STATE, "admitDeleted").encode())})}


def provider(token, launch, candidate):
    class Scripted(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            if (self.path != "/v1/chat/completions"
                    or not hmac.compare_digest(self.headers.get("Authorization", ""), "Bearer " + token)):
                self.send_error(403)
                return
            length = int(self.headers.get("Content-Length", 0))
            if not 0 < length < 2_000_000:
                self.send_error(400)
                return
            packet = json.loads(self.rfile.read(length))
            if (packet.get("model") != MODEL or launch not in json.dumps(packet.get("messages"))
                    or self.server.turns >= 2):
                self.send_error(409)
                return
            if self.server.turns == 0:
                if not any(t["function"]["name"] == "write_file" for t in packet.get("tools", [])):
                    self.send_error(422)
                    return
                arguments = {"path": "resume_schedule.rs", "content": candidate.decode()}
                delta = {"tool_calls": [{"index": 0, "id": "restore", "type": "function",
                                         "function": {"name": "write_file", "arguments": json.dumps(arguments)}}]}
                finish = "tool_calls"
            else:
                delta, finish = {"content": launch}, "stop"
            self.server.turns += 1
            frames = [{"index": 0, "delta": delta, "finish_reason": None},
                      {"index": 0, "delta": {}, "finish_reason": finish}]
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for frame in frames:
                self.wfile.write(b"data: " + encode({"choices": [frame]}) + b"\n\n")
            self.wfile.write(b"data: [DONE]\n\n")

    return Scripted


def harness(home, launch, base, approved):
    token = secrets.token_hex(32)
    workspace = home / "workspace"
    workspace.mkdir()
    profile = home / ".trogonai-agent"
    profile.mkdir(mode=0o700)
    save(workspace / "approved.rs", approved)
    save(workspace / "resume_schedule.rs", base)
    contract = home / "contract.json"
    write(contract, CONTRACT)
    with HTTPServer(("127.0.0.1", 0), provider(token, launch, approved)) as server:
        server.turns = 0
        settings = {"protocol": "openai-chat-completions", "tool_choice_mode": "send",
                    "auth": {"type": "bearer", "env": "LOCAL_PROVIDER_TOKEN"},
                    "base_url": f"http://127.0.0.1:{server.server_port}/v1"}
        write(profile / "settings.json",
              {"provider": PROVIDER, "models": {PROVIDER: MODEL}, "providers": {PROVIDER: settings},
               "context": False, "session_titles": False})
        env = environment(home, LOCAL_PROVIDER_TOKEN=token, TROGONAI_AGENT_DISABLE_KEYCHAIN="1",
                          TROGONAI_AGENT_AUTO_UPGRADE="0", TROGONAI_AGENT_MAX_AGENT_STEPS="3",
                          TROGONAI_AGENT_TOOL_COMPONENTS=str(COMPONENTS),
                          TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT=str(COMPONENTS / "trogonai-contract-checker.wasm"))
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            raw = run([BIN / "trogonai-agent", "ask", "--json", "--max-duration", "90",
                       "--contract", contract, "--allow", "write_file:resume_schedule.rs", "--",
                       CONTRACT["goal"] + " Assignment " + launch], cwd=workspace, env=env, timeout=120)
        finally:
            server.shutdown()
            thread.join()
    result = json.loads(raw)
    require(result["exit_code"] == 0 and server.turns == 2 and result["final_output"] == launch
            and result["tool_calls"] == [{"name": "write_file", "status": "success"}]
            and result["model"] == MODEL and result["session_id"], "Harness did not finish the assigned run")
    output = (workspace / "resume_schedule.rs").read_bytes()
    require(output == approved and base != output, "Harness did not restore the reviewed source")
    return output, {"launch_key": launch, "provider": PROVIDER, "model": MODEL, "requests": server.turns,
                    "session_digest": digest(result["session_id"].encode()), "exit_code": result["exit_code"],
                    "candidate_digest": digest(output), "profile_ref": ref(PROFILE)}


def regression(workspace, variant):
    result = subprocess.run(TEST, cwd=workspace, capture_output=True, check=False, timeout=600)
    outcomes = dict(re.findall(r"^test commands::resume_schedule::tests::(\w+) \.\.\. (ok|FAILED)$",
                               result.stdout.decode(), re.MULTILINE))
    control = variant in PROFILE["controls"]
    require(result.returncode == (101 if control else 0), f"Scheduler {variant} could not run")
    check_results(outcomes, control)
    return outcomes


def check_results(outcomes, control):
    expected = {REMOVED, REPLAYED} if control else set()
    require(outcomes.get(PAUSED) == "ok" and {REMOVED, REPLAYED} <= outcomes.keys()
            and all(status == ("FAILED" if key in expected else "ok") for key, status in outcomes.items()),
            "unexpected Scheduler regression results")


def patch(base, source):
    return "".join(difflib.unified_diff(base.decode().splitlines(True), source.decode().splitlines(True),
                                        fromfile=f"a/{INPUT}", tofile=f"b/{INPUT}")).encode()


def execute(state, launch, authorize):
    approved = SOURCE.read_bytes()
    base = mutation(SOURCE, "acceptDeleted").encode()
    with tempfile.TemporaryDirectory(dir=state) as directory:
        root = Path(directory)
        workspace = root / "rsworkspace"
        prepare(workspace)
        # Admission now runs before the command. Only the disposable test runner
        # disables and restores it. The Harness can still write just the command.
        state_path = workspace / EVOLVE
        original_state = state_path.read_bytes()
        require(original_state == STATE.read_bytes(), "state snapshot changed")
        state_path.write_text(mutation(state_path, "admitDeleted"))
        (workspace / DECIDE).write_bytes(base)
        require((workspace / DECIDE.with_suffix("") / "tests.rs").read_bytes() == TESTS.read_bytes(),
                "test snapshot changed")
        controls = {"acceptDeleted": regression(workspace, "acceptDeleted")}
        authorize()
        candidate, receipt = harness(root, launch, base, approved)
        (workspace / DECIDE).write_bytes(candidate)
        controls["admitDeleted"] = regression(workspace, "admitDeleted")
        state_path.write_bytes(original_state)
        controls["restored"] = regression(workspace, "restored")
    save(state / "candidate.rs", candidate)
    save(state / "change.patch", patch(base, candidate))
    write(state / "controls.json", controls)
    write(state / "harness.json", receipt)


def inspect(state, launch, source):
    controls, receipt = read(state / "controls.json"), read(state / "harness.json")
    require(set(controls) == {*PROFILE["controls"], "restored"}, "missing control")
    check_results(controls["restored"], False)
    for control in PROFILE["controls"]:
        check_results(controls[control], True)
        require(controls[control].keys() == controls["restored"].keys(), "missing regression")
    candidate = (state / "candidate.rs").read_bytes()
    diff = (state / "change.patch").read_bytes()
    require(candidate == SOURCE.read_bytes() and digest(candidate) == source["resume_digest"]
            and digest(STATE.read_bytes()) == source["state_digest"]
            and diff == patch(mutation(SOURCE, "acceptDeleted").encode(), candidate)
            and receipt["launch_key"] == launch and receipt["provider"] == PROVIDER
            and receipt["exit_code"] == 0 and receipt["candidate_digest"] == digest(candidate)
            and receipt["profile_ref"] == ref(PROFILE) and receipt["requests"] == 2
            and receipt["model"] == MODEL and re.fullmatch("[a-f0-9]{64}", receipt["session_digest"]),
            "candidate receipt mismatch")
    return {"run_ref": ref(receipt), "controls_ref": ref(controls), "source_ref": ref(source),
            "patch_ref": "sha256:" + digest(diff), "resume_digest": digest(candidate)}
