"""Inspect the full live request before any field is redacted or discarded."""

import json
import re

_BOUNDARY = re.compile(r"(?<![a-z0-9_.-])/home/[^/\s]+/")
_EMAIL = re.compile(r"[a-z0-9._%+-]@[a-z0-9.-]+\.[a-z]{2,}")
_CREDENTIAL = re.compile(
    r'"(?:authorization|api[-_]?key|token|(?:access|refresh)[-_]?token|'
    r'password|client[-_]?secret|cookie)"\s*:'
)
_KEY = re.compile(r"\b(?:sk-|gh[pousr]_|github_pat_|akia)[a-z0-9_-]{12,}")
_ESCAPE = re.compile(r'(?<!\\)\\+(u[a-fA-F0-9]{4}|["/])')
_MARKERS = (
    "/users/",
    "/volumes/",
    "/private/var/folders/",
    "/.ssh/",
    "/.aws/",
    "/.codex/",
    ".internal.trogonai.md",
    ".homelab.",
    "private key-----",
    "bearer ",
    "<environment_context>",
    "<skills_instructions>",
    "<permissions instructions>",
    "<system-reminder>",
    "full_thread_summary",
    "agents.md instructions for",
    "/bench/",
    "harness-fidelity/",
    "openai-responses.json",
    '"case_id"',
    "expected_behavior",
    "reply_script",
    "reference_sha",
)


def _unique_fields(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate field")
    return result


def audited_body(raw: bytes, markers: tuple[str, ...]) -> dict:
    body = json.loads(raw.decode(), object_pairs_hook=_unique_fields)
    if not isinstance(body, dict):
        raise TypeError("expected request object")

    # Tool arguments can themselves be encoded JSON. Inspect a decoded view
    # without changing the original request used by the comparison.
    text = json.dumps(body, ensure_ascii=False, allow_nan=False)
    if "\\" in text:
        text = _ESCAPE.sub(
            lambda match: (
                chr(int(match[1][1:], 16)) if match[1].startswith("u") else match[1]
            ),
            text,
        ).replace("\\\\", "/")
    text = text.lower()
    if (
        any(marker in text for marker in _MARKERS)
        or any(marker.lower() in text for marker in markers)
        or ("/home/" in text and _BOUNDARY.search(text))
        or ("@" in text and _EMAIL.search(text))
        or _CREDENTIAL.search(text)
        or (
            any(prefix in text for prefix in ("sk-", "gh", "akia"))
            and _KEY.search(text)
        )
    ):
        raise ValueError("request withheld")
    return body
