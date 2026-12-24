"""Local MCP stdio adapter. One operator-selected private interview per process."""

import argparse
import json
import os
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

from .decisions import review
from .interview import export, resume, start
from .model import generate, load_profile, require, unique

VERSIONS = ("2025-11-25", "2025-06-18")
LIMIT = 128 * 1024
TEXT = {"type": "string", "minLength": 1, "maxLength": 1024}
ROLE = {"type": "string", "enum": ["domain", "administrator"]}
NAMES = {"type": "array", "items": TEXT, "minItems": 1, "maxItems": 16}


def structure(**fields):
    return {"type": "object", "properties": fields, "required": list(fields), "additionalProperties": False}


PROFILE = structure(
    namespace=TEXT,
    stream=TEXT,
    title=TEXT,
    description=TEXT,
    assumptions={"type": "array", "items": TEXT, "minItems": 1, "maxItems": 32},
    states={**NAMES, "description": "Initial state first. Use PascalCase labels."},
    commands={**NAMES, "description": "Human entry command first. Use PascalCase labels."},
    transitions={
        "type": "array",
        "minItems": 1,
        "maxItems": 128,
        "items": {"type": "array", "minItems": 4, "maxItems": 4, "items": TEXT},
        "description": "Rows [state, command, event, nextState]. Omitted pairs refuse.",
    },
    questions={
        "type": "array",
        "minItems": 1,
        "maxItems": 32,
        "items": {"type": "array", "minItems": 4, "maxItems": 4, "prefixItems": [TEXT, ROLE, NAMES, TEXT]},
        "description": "Rows [slug, domain or administrator, affected command names, question].",
    },
)
TOOLS = {
    "checkout_example": (
        "Read a provisional example. Only use it for an explicitly requested payment flow.",
        {},
    ),
    "propose": (
        (
            "Record a new structured proposal from the conversation. Make assumptions explicit. "
            "Keep unknowns open. Never submit credentials or actual customer data."
        ),
        {"profile": PROFILE},
    ),
    "questions": ("Read pending policy questions and affected cases. Ask the owner before deciding.", {}),
    "flag": (
        "Ask for a human decision on a specific scenario. This holds the scenario.",
        {"scenario": TEXT, "question": TEXT, "role": ROLE},
    ),
    "inspect": ("Read the proposal and generated scenarios. Check declared behavior for contradictions.", {}),
    "export": ("Write a private Atlas manifest, native inspection, visual model and review snapshot.", {}),
}


class Session:
    def __init__(self, folder, inspector, trust=None):
        folder.mkdir(mode=0o700, exist_ok=True)
        require(
            not folder.is_symlink()
            and folder.is_dir()
            and folder.stat().st_uid == os.getuid()
            and not (folder.stat().st_mode & 0o077),
            "Require a private session directory",
        )
        self.folder = folder.resolve()
        self.journal = self.folder / "interview.db"
        self.inspector = inspector.resolve()
        self.trust = trust

    def call(self, name, args):
        require(
            name in TOOLS and isinstance(args, dict) and args.keys() == TOOLS[name][1].keys(),
            "Unknown tool or invalid arguments",
        )
        if name == "checkout_example":
            return load_profile()
        for ending in ("", "-journal", "-wal", "-shm"):
            file = self.journal.with_name(self.journal.name + ending)
            require(
                not file.is_symlink() and (not file.exists() or file.is_file() and file.stat().st_nlink == 1),
                "Use an unlinked private journal",
            )
        if name == "propose":
            require(not self.journal.exists(), "The session already has a proposal")
            start(self.journal, args["profile"], {})
        _, profile = resume(self.journal)
        action = dict(action="flag", **args) if name == "flag" else None
        queue = review(self.journal, profile, int(time.time()), action=action, trust=self.trust)
        if name == "inspect":
            return {
                "proposal": profile,
                "model": generate(profile),
                "held": queue["held"],
                "authority": "draft",
            }
        if name == "export":
            output = self.folder / f"snapshot-{time.time_ns()}"
            export(output, profile, queue, self.inspector)
            return {
                "directory": output.name,
                "visual": "index.html",
                "model": "model.yaml",
                "report": "native.json",
                "held": queue["held"],
                "approval": "none",
                "source_correspondence": "unproved",
            }
        fields = ("id", "status", "question", "role", "scenarios")
        return {
            "issues": [
                {k: issue[k] for k in fields}
                for issue in queue["issues"]
                if issue["status"] != "approved locally"
            ],
            "held": queue["held"],
            "release_authorized": False,
        }


def error(identifier, code, message):
    return {"jsonrpc": "2.0", "id": identifier, "error": {"code": code, "message": message}}


def serve(session, source, sink):
    phase = "new"
    while line := source.readline(LIMIT + 1):
        if len(line) > LIMIT:
            print(json.dumps(error(None, -32600, "Oversized request")), file=sink, flush=True)
            return
        try:
            msg = json.loads(line, object_pairs_hook=unique)
        except (ValueError, RecursionError):
            print(json.dumps(error(None, -32700, "Invalid JSON")), file=sink, flush=True)
            continue
        if not isinstance(msg, dict) or msg.get("jsonrpc") != "2.0" or not isinstance(msg.get("method"), str):
            print(json.dumps(error(None, -32600, "Invalid request")), file=sink, flush=True)
            continue
        method, params = msg["method"], msg.get("params", {})
        if "id" not in msg:
            if method == "notifications/initialized" and phase == "ack":
                phase = "ready"
            continue
        i = msg["id"]
        response = {"jsonrpc": "2.0", "id": i}
        if type(i) not in (str, int) or not isinstance(params, dict):
            response = error(None, -32600, "Invalid request")
        elif method == "initialize" and phase == "new" and isinstance(params.get("protocolVersion"), str):
            offered = params["protocolVersion"]
            response["result"] = {
                "protocolVersion": offered if offered in VERSIONS else VERSIONS[0],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "atlas-interview", "version": "1"},
            }
            phase = "ack"
        elif method == "ping":
            response["result"] = {}
        elif phase != "ready":
            response = error(i, -32600, "Initialize first")
        elif method == "tools/list":
            response["result"] = {
                "tools": [
                    {"name": name, "description": desc, "inputSchema": structure(**fields)}
                    for name, (desc, fields) in TOOLS.items()
                ]
            }
        elif method == "tools/call":
            try:
                value = session.call(params["name"], params.get("arguments", {}))
                response["result"] = {
                    "content": [{"type": "text", "text": json.dumps(value)}],
                    "isError": False,
                }
            except (
                KeyError,
                TypeError,
                ValueError,
                RecursionError,
                OSError,
                sqlite3.Error,
                subprocess.SubprocessError,
            ):
                response["result"] = {
                    "isError": True,
                    "content": [
                        {
                            "type": "text",
                            "text": "Request refused. Check the proposal, session state, scenario and local prerequisites.",
                        }
                    ],
                }
        else:
            response = error(i, -32601, "Unsupported method")
        print(json.dumps(response), file=sink, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--session", type=Path, required=True)
    parser.add_argument("--inspector", type=Path, required=True)
    parser.add_argument("--trust", type=Path)
    options = parser.parse_args()
    os.umask(0o077)
    serve(Session(options.session, options.inspector, options.trust), sys.stdin.buffer, sys.stdout)
