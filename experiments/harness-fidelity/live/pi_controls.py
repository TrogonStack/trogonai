"""Select real Pi session and output files before a controlled reference run."""

import hashlib
import json
import os
import re
import stat
from contextlib import ExitStack
from pathlib import Path
from urllib.parse import quote
from uuid import UUID

_SESSION = re.compile(r"[0-9a-f]{5}-[0-9a-f]{6}")
_RECOVERY = re.compile(r"pi-bash-([0-9a-f]{16})\.log")
_LOG = "events.jsonl"
_PI_CLI = [
    "/usr/local/bin/node",
    "--import",
    "file:///opt/pi/packages/coding-agent/src/experimental/source-resolver.ts",
    "/opt/pi/packages/coding-agent/src/cli.ts",
]

# Only Pi's output file allocator sees this source of filename entropy.
# The allocator still picks the prefix, extension, mode and exclusive create.
_LOADER = """
import {registerHooks} from "node:module";
const allocator = "file:///opt/pi/packages/coding-agent/src/utils/output-files.ts";
const source = `
let used = false;
export function randomBytes(size) {
    if (used || size !== 8) throw Error("unexpected output allocation");
    used = true;
    return Buffer.from("FIXTURE_HEX", "hex");
}`;
// Choose the agent's routing identity at SDK construction. The session
// manager retains its separate log identity. No provider payload hook.
const sdk = "file:///opt/pi/packages/coding-agent/src/core/sdk.ts";
registerHooks({
    load(url, context, next) {
        const result = next(url, context);
        if (url !== sdk) return result;
        const code = result.source.toString();
        const binding = "sessionId: sessionManager.getSessionId(),";
        if (code.split(binding).length !== 2) throw Error("unexpected SDK session binding");
        return {...result, source: code.replace(binding, 'sessionId: "FIXTURE_ROUTE",')};
    },
    resolve(specifier, context, next) {
        if (context.parentURL === allocator && specifier === "node:crypto") {
            return {shortCircuit: true, url: "data:text/javascript," + encodeURIComponent(source)};
        }
        return next(specifier, context);
    }
});
"""


def _header(cwd, session_id):
    return {
        "type": "session",
        "version": 3,
        "id": session_id,
        "timestamp": "2026-12-13T15:00:00.000Z",
        "cwd": str(cwd),
    }


def controlled_command(cmd, *, home, cwd, session_id, recovery_name, env):
    """Use Pi's --session support to start with an empty conversation."""
    match = _RECOVERY.fullmatch(recovery_name)
    if not match or not _SESSION.fullmatch(session_id):
        raise ValueError("invalid Pi fixture identity")
    if (
        home.resolve() != home
        or home == Path.home().resolve()
        or env.get("HOME") != str(home)
        or cmd[:4] != _PI_CLI
        or cmd[-2] != "-p"
        or "--session-id" in cmd
        or "--session" in cmd
    ):
        raise ValueError("expected a disposable Pi print-mode launch")
    agent = home / ".trogonai-agent"
    agent.mkdir(mode=0o700)
    session = agent / "sessions" / session_id
    session.mkdir(mode=0o700, parents=True)
    log = session / _LOG
    with os.fdopen(
        os.open(log, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w"
    ) as stream:
        stream.write(json.dumps(_header(cwd, session_id)) + "\n")
    private = session / ".bash-output"
    private.mkdir(mode=0o700)
    env["TMPDIR"] = str(private)
    partition = hashlib.sha256(b"responses-cache-v1\0" + session_id.encode()).digest()[
        :16
    ]
    loader = "data:text/javascript," + quote(
        _LOADER.replace("FIXTURE_HEX", match[1]).replace(
            "FIXTURE_ROUTE", str(UUID(bytes=partition))
        )
    )
    return [cmd[0], "--import", loader, *cmd[1:-2], "--session", str(log), *cmd[-2:]]


def session_evidence(home, cwd, session_id):
    """A seeded header alone does not prove Pi used the file."""
    if not _SESSION.fullmatch(session_id):
        return None
    parts = (".trogonai-agent", "sessions", session_id)
    try:
        with ExitStack() as stack:
            parent = None
            for part in (home, *parts):
                parent = os.open(
                    part, os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY, dir_fd=parent
                )
                stack.callback(os.close, parent)
            fd = os.open(
                _LOG, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent
            )
            with os.fdopen(fd, "rb") as stream:
                info = os.fstat(fd)
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                    return None
                if json.loads(stream.readline(65536)) != _header(cwd, session_id):
                    return None
                for _ in range(16):
                    entry = json.loads(stream.readline(65536))
                    if not isinstance(entry, dict):
                        return None
                    if entry.get("type") != "message":
                        continue
                    message = entry.get("message")
                    if not isinstance(message, dict):
                        return None
                    if message.get("role") == "system":
                        continue
                    if message.get("role") != "user" or not message.get("content"):
                        return None
                    return {"path": str(home.joinpath(*parts, _LOG)), "id": session_id}
    except (OSError, ValueError, RecursionError):
        return None
    return None
