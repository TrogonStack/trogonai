"""One actual print-mode agent run, with an isolated home and a recording server."""

import copy
import hashlib
import json
import os
import platform
import re
import signal
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from history import EMPTY_CUTOFF, HISTORY, OVERFLOW, long_turn
from transcript import CHANGE, IMAGE, MALFORMED, SCRIPTS, UNPAIRED
from variants import COMPLETION, CONTINUE_TASK, RESUMES, expand

BASE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BASE / "recorder"))
from provider import RecordingProvider
from runner import SYNTHETIC_API_KEY, _restore_inputs

PINS = {
    "fh": "67a968330f376e5b3791e2778caf27cd908c5781",
    "pi": "7cf495dd7a90b837afe3ca5eaf35180f561e4b8f",
}
# A fixture change must not silently expand the commands run in a real shell.
COMMANDS = {
    CHANGE,
    MALFORMED,
    UNPAIRED,
    IMAGE,
    "",
    "printf ready",
    "true",
    "exit 7",
    "printf t",
    "printf one",
    "printf two",
    "printf ok",
    'printf "$0"',
    'printf "$FREEHAND_SESSION"',
    "env | grep '^PI_'",
    "python3 -c \"print('A'*50000)\"",
    "python3 -c \"print('line\\\\n'*2500)\"",
    "printf before; sleep 5; printf after",
    "printf start; sleep 1; printf mid",
}
BUDGET_CASE = "fh.loop.max-turns"
BUDGET_CALL = {
    "type": "function_call",
    "name": "bash",
    "arguments": {"command": "printf ok", "description": "Print ok"},
}
TASK = "Run the fixture task and report the result."
FIXTURE_USER = "node"


def script_for(case, record):
    if record["reply_script"]:
        return expand(case, record["reply_script"])
    end = {"type": "message", "text": "Synthetic completion."}
    if case == BUDGET_CASE:
        return [BUDGET_CALL] * 1000
    if case in SCRIPTS:
        return [*copy.deepcopy(SCRIPTS[case]), end]
    if case == "fh.loop.empty-and-cutoff":
        return [*EMPTY_CUTOFF, end]
    if case in HISTORY:
        return [*long_turn(case, BASE / "cases/fixtures" / case / "tree"), end]
    if case == "pi.tools.parallel":
        calls = [
            {"type": "function_call", "name": "read", "arguments": {"path": path}}
            for path in ("a.txt", "b.txt")
        ]
    elif case == "fh.bash.parallel-serial":
        calls = [
            {
                "type": "function_call",
                "name": "bash",
                "arguments": {
                    "command": "printf " + word,
                    "description": "Print " + word,
                },
            }
            for word in ("one", "two")
        ]
    else:
        return []
    return [
        {"type": "function_calls", "calls": calls},
        {"type": "message", "text": "Synthetic completion."},
    ]


def check_script(replies):
    if len(replies) == 1000 and all(reply == BUDGET_CALL for reply in replies):
        return
    if not replies or replies[-1].get("type") != "message":
        raise ValueError("requires a complete single-turn script")
    for group in replies[:-1]:
        if (
            group in EMPTY_CUTOFF
            or group == COMPLETION
            or group == OVERFLOW
            or any(
                group == script[-1] and group.get("type") == "http_error"
                for script in SCRIPTS.values()
            )
            or group == {"type": "message", "text": "Synthetic summary."}
        ):
            continue
        if group.get("type") == "function_calls":
            if not group.get("calls"):
                raise ValueError("missing tool calls")
            for call in group["calls"]:
                check_call(call)
        else:
            check_call(group)


def check_call(item):
    if item.get("type") != "function_call":
        raise ValueError("requires a specialized driver")
    args = item["arguments"]
    if item.get("name") == "bash":
        if args["command"] not in COMMANDS:
            raise ValueError("unreviewed command")
    elif item.get("name") in ("read", "edit", "write"):
        if args["path"] not in {
            "a.txt",
            "b.txt",
            "notes.txt",
            "long.txt",
            "nested/out.txt",
            "pixel.png",
            "crlf-bom.txt",
            "fuzzy.txt",
            "wide-line.txt",
            "empty.txt",
        }:
            raise ValueError("unreviewed file")
    else:
        raise ValueError("unreviewed tool")


def file_state(work):
    state = {}
    for path in sorted(work.rglob("*")):
        rel = path.relative_to(work)
        if rel.parts[0] == ".git":
            continue
        if path.is_symlink():
            state[str(rel)] = {"link": os.readlink(path)}
        elif path.is_file():
            with path.open("rb") as f:
                digest = hashlib.sha256()
                for block in iter(lambda: f.read(65536), b""):
                    digest.update(block)
            state[str(rel)] = digest.hexdigest()
    return state


def recovery_files(root, reference=None):
    """Hash reviewed recovery locations without following a path from the model."""
    pattern = {
        None: r"(?:[^/]+/)*\.bash-output/[^/]+",
        "fh": r"sessions/[^/]+/log/outputs/t[0-9]+_c[0-9]+\.txt",
        "pi": r"pi-bash-[^/]+\.log",
    }[reference]
    files = {}
    if root.is_symlink():
        return files
    for parent, _, names in os.walk(root, followlinks=False):
        for name in names:
            path = Path(parent) / name
            if not re.fullmatch(pattern, path.relative_to(root).as_posix()):
                continue
            if path.is_symlink() or not path.is_file() or path.stat().st_nlink != 1:
                continue
            with path.open("rb") as stream:
                files[str(path)] = hashlib.file_digest(stream, "sha256").hexdigest()
    return files


def _session_record(parent, name):
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    with os.fdopen(fd, "rb") as stream:
        metadata = os.fstat(fd)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
            return None
        limit = 65536
        read = stream.read if name == "session.json" else stream.readline
        raw = read(limit + 1)
        if len(raw) > limit:
            return None
        record = json.loads(raw.decode("utf-8"))
        return record if isinstance(record, dict) else None


def shell_session(home, cwd, style, *, reference, controlled=False):
    """Bind shell values to a single session created in the restored home."""
    if not reference:
        parts = (".trogonai-agent", "sessions")
        pattern = r"([A-Za-z0-9_-]{12})"
        log = "events.jsonl"
    elif controlled and style == "fh":
        parts = (".trogonai-agent", "sessions")
        pattern = r"([0-9a-f]{5}-[0-9a-f]{6})"
        log = "session.json"
    elif style == "fh":
        parts = ("sessions",)
        pattern = r"([0-9]{8}-[0-9]{6}-[0-9a-f]{6})"
        log = "session.json"
    else:
        encoded = re.sub(r"[/\\:]", "-", str(cwd).removeprefix("/"))
        parts = (".pi", "agent", "sessions", f"--{encoded}--")
        pattern = r".+_([0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12})\.jsonl"
        log = None

    # Open one component at a time. No path from a tool result is ever opened.
    try:
        with ExitStack() as stack:

            def directory(name, parent=None):
                fd = os.open(
                    name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent
                )
                stack.callback(os.close, fd)
                return fd

            parent = directory(home)
            for part in parts:
                parent = directory(part, parent)
            matches = [
                m for name in os.listdir(parent) if (m := re.fullmatch(pattern, name))
            ]
            if len(matches) != 1:
                return None
            name, sid = matches[0].group(0, 1)
            path = home.joinpath(*parts, name)
            if log:
                parent = directory(name, parent)
                path /= log
            header = _session_record(parent, path.name)
            if not reference:
                # The native conversation log starts with a checkpoint. Its
                # sibling metadata binds the session directory to this cwd.
                if not header or header.get("event") != {"component_publication": {}}:
                    return None
                checkpoint = header.get("canonical_checkpoint")
                if (
                    not isinstance(checkpoint, dict)
                    or checkpoint.get("kind") != "descriptor"
                ):
                    return None
                header = _session_record(parent, "session.json")
    except (OSError, ValueError, RecursionError):
        return None

    if not header or header.get("id") != sid:
        return None
    if reference and style == "pi":
        timestamp = header.get("timestamp")
        if header.get("type") != "session" or not isinstance(timestamp, str):
            return None
        if not re.fullmatch(
            r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}Z",
            timestamp,
        ):
            return None
        if name != re.sub(r"[:.]", "-", timestamp) + f"_{sid}.jsonl":
            return None
    if header.get("cwd" if reference else "workspace_root") != str(cwd):
        return None
    if style == "fh":
        return {"path": str(path.parent)}
    return {"path": str(path), "id": sid}


class BudgetRecorder(RecordingProvider):
    """Keep exact request identity without storing a thousand copies of growing history."""

    def _record(self, kind, payload):
        if kind == "request" and isinstance(payload.get("body"), dict):
            body = payload["body"]
            payload = {
                "path": payload["path"],
                "body_sha256": hashlib.sha256(
                    json.dumps(body, sort_keys=True).encode()
                ).hexdigest(),
                "input_count": len(body.get("input", [])),
                "body": {k: v for k, v in body.items() if k != "input"},
            }
        super()._record(kind, payload)


def make_recorder(case, model, replies, root):
    provider = BudgetRecorder if case == BUDGET_CASE else RecordingProvider
    return provider(
        case_id=case,
        script=replies,
        model=model,
        log_path=root / "trace.jsonl",
        audit=True,
        audit_markers=(SYNTHETIC_API_KEY,),
    )


def config(path, settings):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    path.write_text(json.dumps(settings))
    path.chmod(0o600)


def reference(style, home, work, api, model, record, env):
    trust = record["trust"]
    if style == "fh":
        env["PYTHONPATH"] = "/opt/fh:/opt/libs"
        # The restored user file and skills are directly under this directory.
        env["FREEHAND_HOME"] = str(home)
        config(
            home / "config.json",
            {
                "projects": {str(work): trust},
                "context_window": record["model"]["context_window"],
            },
        )
        return [
            "/usr/bin/python3",
            "-B",
            "-m",
            "freehand",
            "--provider",
            "openai-responses",
            "--api-key-env",
            "LOOPBACK_KEY",
            "--api-base",
            api,
            "--model",
            model,
            "-p",
            TASK,
        ]
    config(
        home / ".pi/agent/models.json",
        {
            "providers": {
                "loopback": {
                    "baseUrl": api,
                    "api": "openai-responses",
                    "apiKey": "LOOPBACK_KEY",
                    "models": [
                        {
                            "id": model,
                            "reasoning": True,
                            "input": ["text", "image"],
                            "contextWindow": record["model"]["context_window"],
                            "maxTokens": 64000,
                        }
                    ],
                }
            }
        },
    )
    return [
        "/usr/local/bin/node",
        "--import",
        "file:///opt/pi/packages/coding-agent/src/experimental/source-resolver.ts",
        "/opt/pi/packages/coding-agent/src/cli.ts",
        "--provider",
        "loopback",
        "--model",
        model,
        "--approve" if trust == "trusted" else "--no-approve",
        "--no-extensions",
        "-p",
        TASK,
    ]


def execute(cmd, cwd, env, limit):
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=cwd,
        env=env,
        start_new_session=True,
    )
    timeout = False
    try:
        out, err = proc.communicate(timeout=limit)
    except subprocess.TimeoutExpired:
        timeout = True
        os.killpg(proc.pid, signal.SIGKILL)
        out, err = proc.communicate()
    return proc.returncode, out, err, timeout


def require_reference_container(staging):
    import pwd

    if (
        staging is None
        or Path("/bench").exists()
        or not Path("/sys/class/net/lo").exists()
        or set(os.listdir("/sys/class/net")) != {"lo"}
        or os.getuid() == 0
        or pwd.getpwuid(os.getuid()).pw_name != FIXTURE_USER
    ):
        raise RuntimeError(
            "reference requires private staging in a loopback-only fixture container"
        )


def run(case, binary=None, *, staging=None, pair=None):
    if Path(case).name != case or case.split(".")[0] not in PINS:
        raise ValueError("unknown scenario")
    source = BASE / "cases/fixtures" / case
    raw = (source / "run.json").read_bytes()
    record = json.loads(raw)
    style = case.split(".")[0]
    if record["case_id"] != case or record["reference_sha"] != PINS[style]:
        raise ValueError("case identity mismatch")
    replies = script_for(case, record)
    check_script(replies)
    if binary is None:
        require_reference_container(staging)
    controls = None
    if pair is not None:
        from controls import MODE, Controls

        controls = Controls(pair, case)
    directory = (
        controls.directory()
        if controls
        else tempfile.TemporaryDirectory(dir="/private/tmp" if binary else None)
    )
    with directory as tmp:
        root = Path(tmp).resolve()
        home, work, cwd = _restore_inputs(root, source / "tree", record)
        if staging is not None:
            if Path(staging.name).resolve() != BASE or binary is not None:
                raise ValueError("invalid reference stage")
            staging.cleanup()
        private = root / "tmp"
        private.mkdir()
        env = {
            "PATH": "/usr/local/bin:/usr/bin:/bin"
            if binary is None
            else "/usr/bin:/bin",
            "SHELL": "/bin/bash",
            # FreeHand uses the login label in the Bash declaration. The native
            # process keeps its actual OS identity and sandbox privileges.
            "LOGNAME": FIXTURE_USER,
            "USER": FIXTURE_USER,
            "HOME": str(home),
            "LANG": "C.UTF-8",
            "TMPDIR": str(private),
            "NO_PROXY": "127.0.0.1,localhost",
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        subprocess.run(
            ["/usr/bin/git", "init", "-q", "--template="], cwd=work, env=env, check=True
        )
        env["LOOPBACK_KEY"] = SYNTHETIC_API_KEY
        if style == "pi":
            env["PI_OFFLINE"] = "1"
        model = record["model"]["id"]
        server = make_recorder(case, model, replies, root)
        api = server.start() + "/v1"
        try:
            if binary is None:
                cmd = reference(style, home, work, api, model, record, env)
                if controls:
                    cmd = controls.reference(cmd, home, cwd, private, env)
            else:
                from candidate import (
                    SESSION_MARKER,
                    model_output_limit,
                    native,
                    resume_native,
                )

                cmd = native(
                    binary,
                    home,
                    private,
                    work,
                    api,
                    model,
                    record,
                    env,
                    TASK,
                    controlled=controls is not None,
                )
                if controls:
                    if record["time"]["fixed_utc"] != "2026-12-13T15:00:00Z":
                        raise ValueError("unexpected fixture clock")
                    env.update(
                        FIXTURE_PROJECT=str(work),
                        FIXTURE_TRUST=record["trust"],
                        FIXTURE_HOME=str(home),
                        FIXTURE_DATE=record["time"]["fixed_utc"][:10],
                        FIXTURE_OS="Linux 6.12.0",
                        FIXTURE_ARCH="aarch64",
                    )
                    cmd = controls.candidate(cmd, binary)
            if env.get("LOGNAME") != FIXTURE_USER or env.get("USER") != FIXTURE_USER:
                raise ValueError("inconsistent fixture user")
            before = file_state(work)
            started = time.time()
            start = time.monotonic()
            code, out, err, timeout = execute(
                cmd, cwd, env, 600 if case == BUDGET_CASE else 45
            )
            continuation = None
            if case in RESUMES:
                resume = None
                if code or timeout:
                    continuation = {"status": "first_prompt_failed"}
                elif binary is None:
                    resume = [*cmd[:-2], "-c", "-p", CONTINUE_TASK]
                else:
                    resume = resume_native(cmd, err, CONTINUE_TASK)
                    if resume is None:
                        continuation = {"status": "unusable_session_id"}
                if binary is not None:
                    err = b"".join(
                        line
                        for line in err.splitlines(keepends=True)
                        if SESSION_MARKER not in line
                    )
                if resume is not None:
                    first_request_count = len(server.events()[::2])
                    second, answer, _, expired = execute(resume, cwd, env, 45)
                    continuation = {
                        "status": "exited",
                        "first_request_count": first_request_count,
                        "returncode": second,
                        "timeout": expired,
                        "answer": answer.decode(errors="replace").strip(),
                    }
            duration = time.monotonic() - start
        finally:
            server.stop()
        audit = server.audit_counts()
        events = server.events()
        if audit["blocked"] or audit["checked"] * 2 != len(events):
            raise ValueError("request audit failed")
        result = {
            "audit": audit,
            "case_id": case,
            "side": "reference" if binary is None else "candidate",
            "platform": platform.system(),
            "arch": platform.machine(),
            "pin": record["reference_sha"],
            "record_sha256": hashlib.sha256(raw).hexdigest(),
            "script_sha256": hashlib.sha256(
                json.dumps(replies, sort_keys=True).encode()
            ).hexdigest(),
            "fixture": record["initial_filesystem"]["digest"],
            "task": TASK,
            "model": model,
            "trust_input": record["trust"],
            "fixture_user": env["LOGNAME"],
            "cwd": str(cwd),
            "home": str(home),
            "freehand_home": env.get("FREEHAND_HOME"),
            "started": started,
            "seconds": duration,
            "returncode": code,
            "continuation": continuation,
            "timeout": timeout,
            "events": events,
            "exchange_elapsed_ns": server.exchange_elapsed_ns(),
            "before": before,
            "after": file_state(work),
            "answer": out.decode(errors="replace").strip(),
            "error": err.decode(errors="replace")[-1500:] if code else "",
        }
        if binary is not None:
            result["model_output_limit"] = model_output_limit(
                record["model"]["context_window"]
            )
        if controls:
            result["control_mode"] = MODE
            result["pair"] = pair
            result["shell_session"] = controls.evidence(
                home, cwd, binary is None, shell_session
            )
        elif case in {"fh.bash.login-shell", "pi.bash.session-env"}:
            result["shell_session"] = shell_session(
                home, cwd, style, reference=binary is None
            )
        if case in {"fh.bash.output-recovery", "pi.bash.tail-recovery"}:
            if binary is None and not controls:
                result["session_recovery"] = recovery_files(
                    private if style == "pi" else home, style
                )
            else:
                result["session_recovery"] = recovery_files(home)
        return json.loads(json.dumps(result).replace(SYNTHETIC_API_KEY, "[redacted]"))
