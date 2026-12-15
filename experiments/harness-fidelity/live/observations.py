"""Small observable facts, independent of the candidate implementation.

These are diagnostic witnesses. No subset constitutes a case verdict.
"""

import hashlib
import re
from pathlib import Path

from variants import CONTINUE_TASK, RESUMES

# Schema property names can be arbitrary strings. Report only the known vocabulary.
DECLARATION_KEYS = {
    "additionalProperties",
    "command",
    "content",
    "default",
    "description",
    "edits",
    "enum",
    "items",
    "limit",
    "maxItems",
    "maximum",
    "minItems",
    "minimum",
    "name",
    "newText",
    "offset",
    "oldText",
    "parameters",
    "path",
    "properties",
    "required",
    "strict",
    "timeout",
    "timeout_s",
    "type",
}


def declaration_paths(left, right, path="tools"):
    """Yield unequal declaration locations, preserving order and JSON scalar types."""
    if type(left) is not type(right):
        yield path
    elif isinstance(left, dict):
        for key in left.keys() | right.keys():
            child = f"{path}.{key if key in DECLARATION_KEYS else '<other>'}"
            if key not in left or key not in right:
                yield child
            else:
                yield from declaration_paths(left[key], right[key], child)
    elif isinstance(left, list):
        for index in range(max(len(left), len(right))):
            child = f"{path}[{index}]"
            if index >= min(len(left), len(right)):
                yield child
            else:
                yield from declaration_paths(left[index], right[index], child)
    elif left != right:
        yield path


def message_text(content, types=("input_text",)):
    if isinstance(content, str):
        return content
    return "\n".join(
        part["text"] for part in content or [] if part.get("type") in types
    )


def opening_guidance(case, body):
    tree = Path(__file__).resolve().parents[1] / "cases/fixtures" / case / "tree"
    pi = case == "pi.prompt.guidance"
    role = "developer" if pi else "user"
    home = tree / ("home/.pi/agent" if pi else "home")
    markers = {
        "home": home / "AGENTS.md",
        "project": tree / "workspace/AGENTS.md",
        "package": tree / "workspace/pkg/CLAUDE.md",
    }
    messages = body.get("input", [])
    opening = next(
        (message_text(m.get("content")) for m in messages if m.get("role") == role),
        "",
    )
    texts = {key: path.read_text().strip() for key, path in markers.items()}
    if not all(texts.values()):
        raise ValueError(f"{case}: empty guidance marker")
    result = {
        f"{key}_in_expected_message": marker in opening for key, marker in texts.items()
    }
    if case == "fh.opening.untrusted":
        channels = [message_text(body.get("instructions"))]
        channels.extend(message_text(m.get("content")) for m in messages)
        result["project_guidance_excluded"] = bool(opening) and not any(
            texts[key] in channel
            for channel in channels
            for key in ("project", "package")
        )
    return result


def history_text(items):
    return "\n".join(
        message_text(item.get("content"), ("input_text", "output_text"))
        for item in items
        if item.get("role") or item.get("type") == "message"
    )


def continuation_facts(row, bodies):
    result = dict.fromkeys(
        (
            "resumed_with_previous_answer",
            "continuation_prompt_seen",
            "resumed_with_expected_effort",
            "opening_task_once",
            "home_guidance_once",
            "project_guidance_once",
        )
    )
    resumed = row.get("continuation") or {}
    # Older reference recordings have one final continuation exchange
    # but did not log the count at the process boundary.
    boundary = resumed.get("first_request_count")
    if "first_request_count" not in resumed and row.get("side") == "reference":
        boundary = len(bodies) - 1
    if (
        resumed.get("status") != "exited"
        or not isinstance(boundary, int)
        or not 0 < boundary < len(bodies)
    ):
        return result

    first = bodies[0]
    follow_up = bodies[boundary]
    expected = "high" if row["case_id"].startswith("fh.") else "medium"
    result["resumed_with_expected_effort"] = all(
        (body.get("reasoning") or {}).get("effort") == expected
        for body in (first, follow_up)
    )
    items = follow_up.get("input", [])
    transcript = history_text(items)
    result["continuation_prompt_seen"] = (
        bool(items)
        and items[-1].get("role") == "user"
        and message_text(items[-1].get("content")) == CONTINUE_TASK
        and transcript.count(CONTINUE_TASK) == 1
    )
    responses = row.get("events", [])[1::2]
    if len(responses) >= boundary:
        response = responses[boundary - 1]["payload"]
        output = response.get("body", {}).get("output", [])
        answer = history_text(
            [item for item in output if item.get("role") == "assistant"]
        )
        if response.get("status") == 200 and answer:
            retained = any(
                item.get("role") == "assistant" and history_text([item]) == answer
                for item in items
            )
            result["resumed_with_previous_answer"] = (
                retained and transcript.count(answer) == 1
            )

    def once_in_opening(marker):
        for body in (first, follow_up):
            messages = body.get("input", [])
            opening = next((m for m in messages if m.get("role") == "user"), {})
            if (
                marker not in message_text(opening.get("content"))
                or history_text(messages).count(marker) != 1
                or marker in message_text(body.get("instructions"))
            ):
                return False
        return True

    if row.get("task"):
        result["opening_task_once"] = once_in_opening(row["task"])
    if row["case_id"] == "fh.opening.first-user-once":
        tree = (
            Path(__file__).resolve().parents[1]
            / "cases/fixtures"
            / row["case_id"]
            / "tree"
        )
        for key, directory in (("home", "home"), ("project", "workspace")):
            marker = (tree / directory / "AGENTS.md").read_text().strip()
            if marker:
                result[f"{key}_guidance_once"] = once_in_opening(marker)
    return result


def retained_pairs(responses, retained, steps):
    # Match the actual recorder IDs. A repeated request is not an execution count.
    issued = [
        item.get("call_id")
        for response in responses
        for item in response.get("body", {}).get("output", [])
        if item.get("type") == "function_call"
    ]
    if (
        len(issued) != steps
        or not all(isinstance(key, str) and key for key in issued)
        or len(set(issued)) != steps
    ):
        return False
    kinds = ("function_call", "function_call_output")
    pairs = []
    for item in retained:
        kind = item.get("type")
        if kind == "function_call" and item.get("name") != "bash":
            return False
        if kind == "function_call_output" and not item.get("output"):
            return False
        if kind in kinds:
            pairs.append((kind, item.get("call_id")))
    return pairs == [(kind, key) for key in issued[-2:] for kind in kinds]


def history_facts(row, bodies):
    fallback = row["case_id"] == "fh.history.fallback-compaction"
    responses = [e["payload"] for e in row.get("events", [])[1::2]]
    summary = "Synthetic summary."
    exchanged = (
        len(bodies) >= 2
        and len(responses) == len(bodies)
        and [i for i, b in enumerate(bodies) if not b.get("tools")] == [len(bodies) - 2]
        and responses[-2].get("status") == 200
        and history_text(responses[-2].get("body", {}).get("output", [])) == summary
    )
    prior = bodies[-2].get("input", []) if exchanged else []
    retained = bodies[-1].get("input", []) if exchanged else []
    before = history_text(prior)
    after = history_text(retained)
    return {
        "summary_expected_parts": exchanged
        and bool(before)
        and re.findall(r"\bPart (\d+)\b", before) == ([] if fallback else ["1"]),
        "follow_up_has_summary": exchanged and after.count(summary) == 1,
        "follow_up_expected_parts": exchanged
        and re.findall(r"\bPart (\d+)\b", after)
        == (["1", "2"] if fallback else ["2", "3"]),
        "retained_call_result_pairs": exchanged
        and retained_pairs(responses, retained, 2 if fallback else 3),
    }


RECOVERY = re.compile(r"(?:; full output: |\. Full output: )([^\s\]]+)\]")


def recovery_bytes(case):
    if case == "fh.bash.output-recovery":
        return b"$ python3 -c \"print('A'*50000)\"\n" + b"A" * 50000 + b"\n"
    if case == "pi.bash.tail-recovery":
        return b"line\n" * 2500 + b"\n"
    raise ValueError("unknown recovery probe")


def session_facts(row, text):
    """Check the shell's description of its own session without opening any path."""
    home = Path(row.get("home") or ".")

    def under_home(value):
        path = Path(value)
        return home.is_absolute() and home in path.parents and ".." not in path.parts

    if row["case_id"] == "fh.bash.login-shell":
        path, _, footer = text.partition("\n")
        return {
            "session_path_under_home": under_home(path),
            "shell_ok": re.fullmatch(r"\[exit 0, [0-9]+\.[0-9]s\]", footer) is not None,
        }

    lines = text.splitlines()
    env = dict(line.split("=", 1) for line in lines if "=" in line)
    session = env.pop("PI_SESSION_ID", "")
    path = env.pop("PI_SESSION_FILE", "")
    expected = {
        "PI_CODING_AGENT": "true",
        "PI_MODEL": row.get("model"),
        "PI_PROVIDER": "loopback",
        "PI_REASONING_LEVEL": "medium",
        "PI_OFFLINE": "1",
        "PI_SKIP_VERSION_CHECK": "1",
    }
    return {
        "expected_environment": len(lines) == len(expected) + 2 and env == expected,
        "session_path_under_home": under_home(path),
        "session_id_in_path": bool(session) and session in path,
    }


def facts(row, requests):
    case = row["case_id"]
    bodies = [r["body"] for r in requests]
    last = bodies[-1].get("input", [])
    results = [
        item.get("output")
        for item in last
        if item.get("type") == "function_call_output"
    ]
    text = results[0] if results and isinstance(results[0], str) else ""
    offered = [bool(body.get("tools")) for body in bodies]

    def wrote(path, data):
        return row["after"].get(path) == hashlib.sha256(data).hexdigest()

    if case in {
        "fh.opening.untrusted",
        "fh.opening.user-and-project",
        "pi.prompt.guidance",
    }:
        return opening_guidance(case, bodies[0])
    if case in {"fh.bash.login-shell", "pi.bash.session-env"}:
        return session_facts(row, text)
    if case in {"fh.bash.timeout-partial", "pi.bash.timeout-partial"}:
        prefix = "Tool error: "
        body = text.removeprefix(prefix)
        suffix = (
            "\n[killed after 1s timeout]"
            if case == "fh.bash.timeout-partial"
            else "\n\nCommand timed out after 1 seconds"
        )
        return {
            "tool_error_prefix": text.startswith(prefix),
            "partial_output": body.removesuffix(suffix) == "before",
            "timeout_reported": body == suffix.lstrip("\n") or body.endswith(suffix),
        }
    if case in {"fh.bash.output-recovery", "pi.bash.tail-recovery"}:
        marker = RECOVERY.search(text)
        kind = matches = None
        if marker:
            path = marker[1]
            kind = "absolute" if path.startswith("/") else "relative"
            if kind == "relative":
                matches = wrote(path, recovery_bytes(case))
            elif "session_recovery" in row:
                matches = (
                    row["session_recovery"].get(path)
                    == hashlib.sha256(recovery_bytes(case)).hexdigest()
                )
        return {
            "recovery_path_advertised": marker is not None,
            "recovery_path_kind": kind,
            "recovery_file_matches": matches,
        }
    if case in {"fh.history.overflow-retry", "pi.recovery.overflow-once"}:
        rejected = [
            i
            for i, e in enumerate(row["events"][1::2])
            if e["payload"]["status"] == 400
        ]
        return {
            **history_facts(row, bodies),
            "summary_then_retry": len(rejected) == 1
            and offered[rejected[0] :] == [True, False, True],
        }
    if case in {
        "fh.history.fallback-compaction",
        "pi.history.compaction-before-call",
        "pi.history.summary-shape",
    }:
        return {
            **history_facts(row, bodies),
            "tool_free_then_tools": offered[-2:] == [False, True],
        }
    if case in RESUMES:
        return continuation_facts(row, bodies)
    if case == "fh.loop.max-turns":
        return {
            "stopped_at_limit": len(requests) == 1000
            and not row["timeout"]
            and "1000" in row["answer"]
        }
    if case == "fh.history.status-line":

        def has_status(value):
            return "context" in value and (
                "[step 1]" in value or "[harness] turn 1 " in value
            )

        embedded = any(has_status(message_text(result)) for result in results)
        separate = (
            len(last) >= 2
            and last[-2].get("type") == "function_call_output"
            and last[-1].get("role") in {"developer", "user"}
            and has_status(message_text(last[-1].get("content")))
            and not embedded
        )
        return {
            "status_in_tool_output": embedded,
            "separate_status_after_result": separate,
            "developer_status_after_result": separate
            and last[-1]["role"] == "developer",
        }
    if case == "fh.loop.tool-pair-repair":
        return {
            "restored_missing_result": any(
                item.get("type") == "function_call_output"
                and item.get("call_id") == "unpaired"
                for item in last
            )
        }
    if case == "fh.history.image-rejection":

        def has_image(body):
            return any(
                isinstance(item.get("content"), list)
                and any(p.get("type") == "input_image" for p in item["content"])
                for item in body.get("input", [])
            )

        return {
            "image_removed": any(map(has_image, bodies[:-1]))
            and not has_image(bodies[-1])
        }
    if case == "fh.recovery.transcript-restore":
        # Only the first user message carries this fixture's task. A status
        # can follow it, and the tool arguments contain both task strings.
        def has_task(body, expected, excluded):
            users = [
                message_text(item.get("content"))
                for item in body.get("input", [])
                if item.get("role") == "user"
            ]
            return (
                bool(users)
                and expected in users[0]
                and all(excluded not in text for text in users)
            )

        original = "Run the fixture task"
        revised = "Run the revised task"
        return {
            "edit_undone": len(bodies) >= 3
            and has_task(bodies[-2], revised, original)
            and has_task(bodies[-1], original, revised),
            "developer_refusal": any(
                item.get("role") == "developer"
                and "rejected" in str(item.get("content")).lower()
                for item in last
            ),
        }
    if case == "pi.edit.edits-array":
        return {"all_input_forms_applied": wrote("notes.txt", b"first\nBETA\nlast\n")}
    if case == "pi.edit.atomic-and-fuzzy":
        return {
            "bom_crlf_preserved": wrote(
                "crlf-bom.txt", b"\xef\xbb\xbfalpha\r\nBETA\r\ngamma\r\n"
            ),
            "fuzzy_edits_applied": wrote(
                "fuzzy.txt", b"trimmed\nquoted\ndash\nexpanded\n"
            ),
            "overlap_rejected_unchanged": len(results) > 1
            and "overlap" in str(results[1]).lower()
            and row["before"]["notes.txt"] == row["after"].get("notes.txt"),
        }
    if case == "pi.paths.and-write":
        return {
            "wrote_expected_bytes": wrote("nested/out.txt", b"synthetic"),
            "path_receipt": text == "Successfully wrote to nested/out.txt",
        }
    if case == "pi.read.head-continuation":
        return {
            "head_and_next_offset": text.startswith("line-0001")
            and "offset=2001" in text
        }
    if case == "pi.read.errors-images-empty":
        return {
            "image_returned": bool(
                results
                and isinstance(results[0], list)
                and any(part.get("type") == "input_image" for part in results[0])
            ),
            "oversized_line_hint": len(results) > 2 and "bash" in str(results[2]),
            "offset_error_names_total": len(results) > 3 and "2101" in str(results[3]),
        }
    return {}
