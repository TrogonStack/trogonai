"""Run a Board brief with an offline model and check the actual ResumeSchedule edit."""

import hashlib
import json
import re
import shutil
import subprocess
import tempfile
import time
from contextlib import ExitStack, contextmanager, suppress
from http.client import HTTPConnection, HTTPException
from pathlib import Path

import candidate
from harness_failure import REPORT, Phase
from local import (
    BIN,
    Rejected,
    digest,
    environment,
    port,
    read,
    ref,
    require,
    run,
    save,
    service,
    write,
)

PROVIDER = "harness"
MODEL = "local/scheduler-implementation"
FILE = "resume_schedule.rs"
ORIGINAL_TASK = (
    "Make ResumeSchedule commands comparable by schedule identity for duplicate detection. "
    "Keep the existing command fields and all behavior unchanged. "
    "Preserve the Rust formatting and make the smallest idiomatic change."
)
# Previously signed Board briefs remain bound to their original text and the same Rust oracle.
DERIVE_TASK = ORIGINAL_TASK + " Derive PartialEq and Eq on ResumeSchedule without changing any other code."
TASK = (
    "Guard ResumeSchedule equality by schedule identity for duplicate detection. "
    "The generated command already derives PartialEq and Eq. Add a compile-time Eq assertion "
    "in resume_schedule.rs without changing any other code."
)
IDENTITY_TEST = "resume_command_compares_schedule_identity"
ORACLE = b"""
#[test]
fn resume_command_compares_schedule_identity() {
    fn assert_equivalence<T: Eq>() {}
    assert_equivalence::<ResumeSchedule>();
    let first = resume_job_command("0198fa2f6d0a7b1a8cf9f762e73a1c45");
    let retry = resume_job_command("0198fa2f6d0a7b1a8cf9f762e73a1c45");
    let other = resume_job_command("0198fa2f6d0a7b1a8cf9f762e73a1c46");
    assert_eq!(first, retry);
    assert_ne!(first, other);
}
"""
ORIGINAL_SYSTEM = (
    "Implement the Board task in the Rust file resume_schedule.rs. Use edit_file with "
    "an exact, unique old_string and new_string. The current file is provided below. "
    "Keep the patch focused. Do not use a shell. After making the edit, stop and summarize it."
)
DERIVE_SYSTEM = ORIGINAL_SYSTEM.replace("current file", "current command declaration")
DERIVE_EDIT = "Only the declaration above is in scope. Edit the single derive line in resume_schedule.rs with edit_file now."
DECLARATION = r"(?m)^#\[derive\([A-Za-z, ]+\)\]\npub struct ResumeSchedule \{\n    pub id: ScheduleId,\n\}$"
SYSTEM = ORIGINAL_SYSTEM.replace("current file", "insertion point")
DECIDER = "impl Decider for ResumeSchedule {"
EDIT = (
    "Immediately before this line insert an anonymous const _: () block. Inside it define an empty "
    "const fn assert_eq<T: Eq>() then call it for ResumeSchedule. Leave a blank line after the block. "
    "Use edit_file now."
)
ASSERTION = b"""const _: () = {
    const fn assert_eq<T: Eq>() {}
    assert_eq::<ResumeSchedule>();
};

"""
TOOLS = "-shell,-write_file,-create_folder,-delete_file,-rename_file,-copy_file,-list_files,-grep_files,-glob_files"
FLAGS = ["--offline", "--host", "127.0.0.1", "--no-webui", "--no-agent", "--log-disable",
         "--parallel", "1", "--ctx-size", "16384", "--threads", "3", "--jinja",
         "--reasoning-budget", "0", "--temp", "0", "--alias", MODEL]


def file_hash(path):
    require(path and path.is_file(), "expected a readable model, tool or executable")
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def server_binary():
    binary = shutil.which("llama-server")
    require(binary, "install llama-server for the offline implementation provider")
    return Path(binary).resolve()


def original_contract():
    return ref([ORIGINAL_SYSTEM, TOOLS, FLAGS, candidate.TEST, str(candidate.INPUT), digest(ORACLE)])


def derive_contract():
    return ref([DERIVE_SYSTEM, DERIVE_EDIT, DECLARATION, TOOLS, FLAGS, candidate.TEST,
                str(candidate.INPUT), digest(ORACLE)])


def contract():
    return ref([SYSTEM, EDIT, DECIDER, digest(ASSERTION), TOOLS, FLAGS, candidate.TEST,
                str(candidate.INPUT), digest(ORACLE)])


def task_for(base):
    text = base.decode()
    if re.search(r"\bstruct\s+ResumeSchedule\b", text):
        require(len(re.findall(DECLARATION, text)) == 1, "expected one ResumeSchedule declaration")
        return DERIVE_TASK
    require(text.count(DECIDER) == 1 and DECIDER in text.splitlines() and ASSERTION not in base,
            "expected one ResumeSchedule assertion site")
    return TASK


def edit_prompt(base, task):
    # Board and the receipt retain the launch identity. It is not part of the edit.
    if task_for(base) == TASK:
        require(task == TASK, "expected the generated command assignment")
        return f"{task}\n\n{FILE}\n{DECIDER}\n\n{EDIT}"
    require(task in (ORIGINAL_TASK, DERIVE_TASK), "expected the command declaration assignment")
    declaration = re.search(DECLARATION, base.decode()).group()
    return f"{task}\n\n{FILE}\n{declaration}\n\n{DERIVE_EDIT}"


def profile(model):
    return {"provider": PROVIDER, "model": MODEL, "model_digest": file_hash(model),
            "server": file_hash(server_binary()), "harness": file_hash(BIN / "trogonai-agent"),
            "edit_tool": file_hash(candidate.COMPONENTS / "trogonai-edit-tool.wasm"),
            "read_tool": file_hash(candidate.COMPONENTS / "trogonai-workspace-read-tool.wasm"),
            "contract": contract() if task_for(candidate.SOURCE.read_bytes()) == TASK else derive_contract()}


def scope(project, design_ref, source):
    request = source["request"]
    settings = request["profile"]
    files = {"model_digest", "server", "harness", "edit_tool", "read_tool"}
    if task_for(candidate.SOURCE.read_bytes()) == TASK:
        approved = request["task"] == TASK and settings["contract"] == contract()
    else:
        approved = (request["task"] in (ORIGINAL_TASK, DERIVE_TASK)
                    and settings["contract"] in (original_contract(), derive_contract()))
    require(approved and settings["provider"] == PROVIDER and settings["model"] == MODEL
            and all(re.fullmatch("[a-f0-9]{64}", settings[k]) for k in files),
            "invalid offline implementation request")
    return {"project": project, "design_ref": design_ref,
            "profile_ref": ref(request["profile"]), "base_ref": ref(source),
            "task": request["task"], "path": str(candidate.INPUT)}


def wait_for_model(process, number):
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        require(process.poll() is None, "offline model server stopped before inference")
        client = HTTPConnection("127.0.0.1", number, timeout=2)
        try:
            client.request("GET", "/health")
            if client.getresponse().status == 200:
                return
        except (HTTPException, OSError):
            pass
        finally:
            client.close()
        time.sleep(0.2)
    require(False, "offline model failed to start")


@contextmanager
def track_failure(state, launch):
    phase = Phase.STARTUP

    def entering(step):
        nonlocal phase
        phase = step

    try:
        yield entering
    except (OSError, ValueError, KeyError, TypeError, AttributeError, HTTPException, subprocess.SubprocessError) as error:
        if phase is Phase.INFERENCE and isinstance(error, subprocess.TimeoutExpired):
            phase = Phase.TIMEOUT
        # Child exceptions may include the entire prompt. Keep only the phase.
        with suppress(OSError):
            write(state / REPORT, phase.record(launch))
        raise Rejected(phase.value) from None


def harness(home, launch, base, request, model, entering):
    prompt = edit_prompt(base, request["task"])
    system = SYSTEM if request["task"] == TASK else DERIVE_SYSTEM
    workspace = home / "workspace"
    workspace.mkdir()
    save(workspace / FILE, base)
    config = home / ".trogonai-agent"
    config.mkdir(mode=0o700)
    number = port()
    settings = {"protocol": "openai-chat-completions", "tool_choice_mode": "send",
                "auth": {"type": "none"}, "base_url": f"http://127.0.0.1:{number}/v1"}
    write(config / "settings.json", {"provider": PROVIDER, "models": {PROVIDER: MODEL},
                                     "providers": {PROVIDER: settings}, "context": False,
                                     "session_titles": False})
    env = environment(home, TROGONAI_AGENT_DISABLE_KEYCHAIN="1", TROGONAI_AGENT_AUTO_UPGRADE="0",
                      TROGONAI_AGENT_MAX_AGENT_STEPS="8",
                      TROGONAI_AGENT_TOOL_COMPONENTS=str(candidate.COMPONENTS))
    command = [server_binary(), *FLAGS, "--port", str(number), "--model", model.resolve()]
    with service(command, home) as process:
        wait_for_model(process, number)
        entering(Phase.INFERENCE)
        raw = run([BIN / "trogonai-agent", "ask", "--json", "--max-duration", "240",
                   "--system", system, "--tools", TOOLS, "--deny", "bash",
                   "--allow", "edit_file:" + FILE, "--", prompt],
                  cwd=workspace, env=env, timeout=260)
        require(process.poll() is None, "offline model server stopped during inference")
    entering(Phase.RESPONSE)
    result = json.loads(raw)
    path = workspace / FILE
    require(list(workspace.iterdir()) == [path] and not path.is_symlink() and path.is_file()
            and 0 < path.stat().st_size <= 128 * 1024, "unexpected Harness workspace changes")
    output = path.read_bytes()
    calls = result["tool_calls"]
    require(result["exit_code"] == 0 and result["model"] == MODEL and result["session_id"]
            and all(c["name"] in ("read_file", "edit_file") for c in calls), "unexpected Harness response")
    entering(Phase.EDIT)
    require(any(c["name"] == "edit_file" and c["status"] == "success" for c in calls)
            and output != base, "Harness did not complete a scoped source edit")
    return output, {"launch_key": launch, "provider": PROVIDER, "model": MODEL,
                    "session_digest": digest(result["session_id"].encode()), "exit_code": 0,
                    "candidate_digest": digest(output), "profile_ref": ref(request["profile"]),
                    "task_ref": ref(request["task"]), "base_digest": digest(base),
                    "edits": sum(c["name"] == "edit_file" and c["status"] == "success" for c in calls)}


def bound_scope(state, brief, request_ref=None):
    if request_ref is None:
        request_ref = json.loads(read(state / "issue.json")["body"])["request_ref"]
    require(isinstance(request_ref, str) and re.fullmatch("[a-f0-9]{64}", request_ref),
            "supply the approved implementation request digest")
    return {**brief, "request_ref": request_ref}


def check_scope(base, output):
    if task_for(base) == TASK:
        anchor = DECIDER.encode()
        require(output == base.replace(anchor, ASSERTION + anchor, 1),
                "only the approved compile-time Eq assertion can run locally")
        return
    pattern = rb"(?m)^#\[derive\(([A-Za-z, ]+)\)\]\npub struct ResumeSchedule \{"

    def parts(data):
        matches = list(re.finditer(pattern, data))
        require(len(matches) == 1, "expected one ResumeSchedule derive list")
        match = matches[0]
        names = [part.strip() for part in match.group(1).split(b",")]
        require(len(set(names)) == len(names), "duplicate command derivations")
        return data[:match.start(1)], set(names), data[match.end(1):]

    before, original, after = parts(base)
    left, updated, right = parts(output)
    supported = {b"Debug", b"Clone", b"Eq", b"PartialEq", b"Hash"}
    require(before == left and right == after and original < updated <= supported
            and {b"PartialEq", b"Eq"} <= updated,
            "only new built-in identity traits on the command can run locally")


def check_regressions(outcomes):
    expected = set(re.findall(r"(?m)^#\[test\]\nfn (\w+)\(", candidate.TESTS.read_text()))
    require(set(outcomes) == expected | {IDENTITY_TEST}, "missing Scheduler regression")
    candidate.check_results(outcomes, False)


def regress(workspace, source, base, output, entering=None):
    check_scope(base, output)
    if entering:
        entering(Phase.WORKSPACE)
    candidate.prepare(workspace)
    implementation = workspace / candidate.DECIDE
    tests = implementation.with_suffix("") / "tests.rs"
    original = tests.read_bytes()
    require(implementation.read_bytes() == base and digest(original) == source["test_digest"],
            "Scheduler inputs changed before regression")
    implementation.write_bytes(output)
    if entering:
        entering(Phase.FORMAT)
    run(["rustfmt", "--edition", "2024", "--check", candidate.DECIDE], cwd=workspace)
    tests.write_bytes(original + ORACLE)
    if entering:
        entering(Phase.TESTS)
    outcomes = candidate.regression(workspace, "candidate")
    check_regressions(outcomes)
    require(implementation.read_bytes() == output and tests.read_bytes() == original + ORACLE,
            "regression inputs changed")
    return {"candidate": outcomes}


def execute(state, launch, authorize, source, model):
    request = source["request"]
    base = candidate.SOURCE.read_bytes()
    require(digest(base) == source["resume_digest"], "base file changed before implementation")
    with ExitStack() as stack:
        with tempfile.TemporaryDirectory(dir=state) as directory:
            home = Path(directory)
            authorize()
            entering = stack.enter_context(track_failure(state, launch))
            output, receipt = harness(home, launch, base, request, model, entering)
            entering(Phase.PROFILE)
            require(profile(model) == request["profile"], "model or tools changed during implementation")
            entering(Phase.SCOPE)
            controls = regress(home / "rsworkspace", source, base, output, entering)
        entering(Phase.SAVE)
        save(state / "candidate.rs", output)
        save(state / "change.patch", candidate.patch(base, output))
        write(state / "controls.json", controls)
        write(state / "harness.json", receipt)


def inspect(state, launch, source):
    controls, receipt = read(state / "controls.json"), read(state / "harness.json")
    require(set(controls) == {"candidate"}, "expected candidate regressions")
    check_regressions(controls["candidate"])
    base = candidate.SOURCE.read_bytes()
    output = (state / "candidate.rs").read_bytes()
    diff = (state / "change.patch").read_bytes()
    request = source["request"]
    check_scope(base, output)
    require(output != base and digest(base) == source["resume_digest"]
            and diff == candidate.patch(base, output) and receipt["base_digest"] == digest(base)
            and receipt["launch_key"] == launch and receipt["provider"] == PROVIDER
            and receipt["model"] == MODEL and receipt["exit_code"] == 0
            and receipt["candidate_digest"] == digest(output) and receipt["task_ref"] == ref(request["task"])
            and receipt["profile_ref"] == ref(request["profile"]) and type(receipt["edits"]) is int
            and receipt["edits"] > 0 and re.fullmatch("[a-f0-9]{64}", receipt["session_digest"]),
            "Harness evidence does not match the Board candidate")
    identity = {"revision": source["revision"], "tree": source["tree"], "path": source["path"],
                "candidate_digest": digest(output)}
    return {"run_ref": ref(receipt), "controls_ref": ref(controls), "source_ref": ref(source),
            "patch_ref": "sha256:" + digest(diff), "candidate_digest": digest(output),
            "candidate_ref": ref(identity).removeprefix("sha256:")}
