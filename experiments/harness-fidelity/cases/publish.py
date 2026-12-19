#!/usr/bin/env python3
"""Publish the source-derived case inventory, finding map and synthetic fixtures."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent
FIXTURES = ROOT / "fixtures"
FREEHAND_SHA = "67a968330f376e5b3791e2778caf27cd908c5781"
PI_SHA = "7cf495dd7a90b837afe3ca5eaf35180f561e4b8f"
CANDIDATE_SHA = "aaaec9b7709a78d930bfc3311a9cdb019ddfa8f2"
RESTORE = "replace workspace and home from tree/"
FIXED_TIME = "2026-12-13T15:00:00Z"


def dump(path: Path, data: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def tree_digest(root: Path) -> str:
    hasher = hashlib.sha256()
    files = sorted(path for path in root.rglob("*") if path.is_file())
    for path in files:
        rel = path.relative_to(root).as_posix()
        hasher.update(rel.encode("utf-8"))
        hasher.update(b"\0")
        hasher.update(hashlib.sha256(path.read_bytes()).hexdigest().encode("ascii"))
        hasher.update(b"\n")
    return hasher.hexdigest()


def finding(fid: str, audit: str, locator: str, summary: str, criticality: str) -> dict:
    return {
        "id": fid,
        "audit": audit,
        "locator": locator,
        "summary": summary,
        "criticality": criticality,
    }


FINDINGS = [
    finding(
        "fh.prompt.identity",
        "freehand",
        "section 1",
        "Headless prompt names a coding agent inside a minimal loop.",
        "high",
    ),
    finding(
        "fh.prompt.tool-bash",
        "freehand",
        "section 1",
        "Headless prompt states the only tool is bash.",
        "high",
    ),
    finding(
        "fh.prompt.transcript-image",
        "freehand",
        "section 1",
        "Prompt points at the editable transcript and image-part viewing.",
        "medium",
    ),
    finding(
        "fh.prompt.status-instruction",
        "freehand",
        "section 1",
        "Prompt says a status line is appended after each step.",
        "high",
    ),
    finding(
        "fh.prompt.finish-cue",
        "freehand",
        "section 1",
        "A reply with no tool call ends the task and should name what was produced.",
        "medium",
    ),
    finding(
        "fh.prompt.interactive-extras",
        "freehand",
        "section 1",
        "Progress, interactive and display notes are interactive or web only.",
        "low",
    ),
    finding(
        "fh.bash.name",
        "freehand",
        "section 2",
        "The public tool name is bash.",
        "critical",
    ),
    finding(
        "fh.bash.description-login",
        "freehand",
        "section 2",
        "Bash description names login-shell execution, account, workdir and timeout.",
        "medium",
    ),
    finding(
        "fh.bash.command-required",
        "freehand",
        "section 2",
        "command is a required string with no schema description.",
        "critical",
    ),
    finding(
        "fh.bash.empty-command",
        "freehand",
        "section 2",
        "An empty command is not rejected by the argument gate used for missing command.",
        "low",
    ),
    finding(
        "fh.bash.timeout-s",
        "freehand",
        "section 2",
        "timeout_s is an integer field; default 120; range 1 to 86400; numeric strings and floats coerce.",
        "critical",
    ),
    finding(
        "fh.bash.description-required",
        "freehand",
        "section 2 / plain error 6",
        "The advertised Bash schema requires description. The runtime argument gate does not.",
        "critical",
    ),
    finding(
        "fh.bash.additional-properties",
        "freehand",
        "section 2",
        "Bash schema sets additionalProperties to false.",
        "high",
    ),
    finding(
        "fh.bash.argument-errors",
        "freehand",
        "section 2",
        "Invalid bash arguments return a not-run error string and skip execution.",
        "medium",
    ),
    finding(
        "fh.bash.login-shell",
        "freehand",
        "section 2",
        "Commands run as bash -lc in a new session with stdin closed.",
        "high",
    ),
    finding(
        "fh.bash.session-env",
        "freehand",
        "section 2",
        "The child environment includes FREEHAND_SESSION.",
        "low",
    ),
    finding(
        "fh.bash.output-log",
        "freehand",
        "section 2",
        "Full command output is written under log/outputs before truncation.",
        "high",
    ),
    finding(
        "fh.bash.middle-truncation",
        "freehand",
        "section 2 / plain error 5",
        "Visible output is cut in the middle at 40000 characters and names the full-output path.",
        "critical",
    ),
    finding(
        "fh.bash.exit-footer",
        "freehand",
        "section 2",
        "A completed command ends with an exit and duration footer.",
        "medium",
    ),
    finding(
        "fh.bash.timeout-partial",
        "freehand",
        "section 2 / plain error 4",
        "A timeout keeps partial output and appends a killed-after-timeout footer.",
        "critical",
    ),
    finding(
        "fh.bash.nonzero-plain",
        "freehand",
        "section 2",
        "A nonzero exit is a plain string result, not an error-flagged tool result.",
        "medium",
    ),
    finding(
        "fh.bash.parallel-serial",
        "freehand",
        "section 2",
        "parallel_tool_calls may be declared while bash calls still run in order.",
        "high",
    ),
    finding(
        "fh.context.environment",
        "freehand",
        "section 3 / plain error 1",
        "The first user message includes an environment block that names cwd.",
        "critical",
    ),
    finding(
        "fh.context.user-instructions",
        "freehand",
        "section 3",
        "User instructions come from the FreeHand home AGENTS.md when present.",
        "high",
    ),
    finding(
        "fh.context.project-walk",
        "freehand",
        "section 3 / plain error 2",
        "Trusted projects load AGENTS.md or CLAUDE.md from git root down to cwd.",
        "critical",
    ),
    finding(
        "fh.context.truncation",
        "freehand",
        "section 3",
        "Instruction files longer than 40000 characters are cut and name the full path.",
        "medium",
    ),
    finding(
        "fh.context.skills",
        "freehand",
        "section 3 / section 9",
        "Eligible skills are listed with name, description and path.",
        "high",
    ),
    finding(
        "fh.context.mcp-note",
        "freehand",
        "section 3 / section 9",
        "Configured MCP servers can be listed; the baseline host keeps MCP off.",
        "low",
    ),
    finding(
        "fh.context.trust",
        "freehand",
        "section 3 / section 9",
        "An untrusted folder drops project files and project skills.",
        "critical",
    ),
    finding(
        "fh.context.first-user",
        "freehand",
        "section 3",
        "The context block is prepended once to the first user message.",
        "critical",
    ),
    finding(
        "fh.status.appended",
        "freehand",
        "section 4 / plain error 3",
        "After tools and notes, a status line is appended to model-visible history.",
        "critical",
    ),
    finding(
        "fh.status.protocol-role",
        "freehand",
        "section 4",
        "The status line uses the protocol's developer, system or user channel.",
        "high",
    ),
    finding(
        "fh.status.content",
        "freehand",
        "section 4 / plain error 10",
        "The status line carries turn, context, window, cached split, cost and session minutes.",
        "high",
    ),
    finding(
        "fh.status.notes-channel",
        "freehand",
        "section 4",
        "Harness notes use the same in-conversation channel as the status line.",
        "medium",
    ),
    finding(
        "fh.history.fallback-compaction",
        "freehand",
        "section 5",
        "Even with compaction disabled, a known window still triggers fallback compaction near window minus reserve.",
        "critical",
    ),
    finding(
        "fh.history.overflow",
        "freehand",
        "section 5",
        "A provider overflow forces one compaction and retry, then context_full.",
        "critical",
    ),
    finding(
        "fh.loop.max-turns",
        "freehand",
        "section 6 / plain error 8",
        "Headless max_turns is 1000 and stopping reports that limit.",
        "high",
    ),
    finding(
        "fh.loop.no-pacing",
        "freehand",
        "section 6",
        "Headless runs add no remaining-step pacing.",
        "medium",
    ),
    finding(
        "fh.loop.cost-cap",
        "freehand",
        "section 6",
        "max_cost_usd defaults to unset.",
        "low",
    ),
    finding(
        "fh.loop.empty-reply",
        "freehand",
        "section 6",
        "An empty completed reply is retried silently up to three consecutive times.",
        "high",
    ),
    finding(
        "fh.loop.cutoff",
        "freehand",
        "section 6",
        "A cut-off reply adds a harness note and continues; incomplete tool calls are not run.",
        "high",
    ),
    finding(
        "fh.loop.rejected-edit",
        "freehand",
        "section 6 / plain error 9",
        "A rejected fresh edit restores last_good only when an edit is pending and the error has the rejection shape.",
        "critical",
    ),
    finding(
        "fh.loop.edit-loaded",
        "freehand",
        "section 6",
        "A successful transcript edit produces a loaded-edit note.",
        "medium",
    ),
    finding(
        "fh.loop.unparsable-edit",
        "freehand",
        "section 6",
        "An unreadable edit keeps the previous transcript and notes the failure.",
        "medium",
    ),
    finding(
        "fh.loop.interrupt",
        "freehand",
        "section 6",
        "User interrupt handling is interactive.",
        "low",
    ),
    finding(
        "fh.loop.tool-pair-repair",
        "freehand",
        "section 6",
        "Resume and unpaired-call errors can trigger tool-pair repair.",
        "medium",
    ),
    finding(
        "fh.loop.stream-stall",
        "freehand",
        "section 6 / section 10",
        "Stream stall detection is transport behavior.",
        "low",
    ),
    finding(
        "fh.transcript.wrapper",
        "freehand",
        "section 7",
        "transcript.json is an items wrapper written with indent 1.",
        "medium",
    ),
    finding(
        "fh.transcript.after-tools",
        "freehand",
        "section 7",
        "The transcript is written after tools and notes, so it matches the next request.",
        "high",
    ),
    finding(
        "fh.transcript.provider-native",
        "freehand",
        "section 7",
        "Upstream items are provider-native; TrogonAI keeps one canonical message type.",
        "low",
    ),
    finding(
        "fh.request.responses",
        "freehand",
        "section 8",
        "Responses defaults include high effort, parallel calls, store false and a session cache key.",
        "high",
    ),
    finding(
        "fh.request.claude",
        "freehand",
        "section 8",
        "Claude defaults include high effort, adaptive thinking and cache breakpoints.",
        "high",
    ),
    finding(
        "fh.request.chat",
        "freehand",
        "section 8",
        "Chat requests send system plus messages and map effort when supported.",
        "medium",
    ),
    finding(
        "fh.request.temperature",
        "freehand",
        "section 8",
        "Temperature and tool_choice stay unset unless a profile sets them.",
        "low",
    ),
    finding(
        "fh.request.no-title",
        "freehand",
        "section 8",
        "Headless runs make no title call.",
        "medium",
    ),
    finding(
        "fh.skills.listed",
        "freehand",
        "section 9",
        "Skills are listed; the model reads matching files itself.",
        "high",
    ),
    finding(
        "fh.subagents.none",
        "freehand",
        "section 9",
        "Neither side exposes subagents.",
        "low",
    ),
    finding(
        "fh.mcp.off",
        "freehand",
        "section 9",
        "MCP stays off in the TrogonAI FreeHand style; upstream reaches MCP through its CLI.",
        "low",
    ),
    finding(
        "fh.permissions.none",
        "freehand",
        "section 9",
        "Upstream has no approval prompts.",
        "medium",
    ),
    finding(
        "fh.permissions.trust",
        "freehand",
        "section 9 / plain error 1",
        "Project instruction loading is gated by folder trust.",
        "critical",
    ),
    finding(
        "fh.upstream.422",
        "freehand",
        "section 10",
        "422 edit-rejection matching includes message-index errors without a content suffix.",
        "medium",
    ),
    finding(
        "fh.upstream.stream-stall",
        "freehand",
        "section 10",
        "Keep-alive-only streams time out at idle times four.",
        "low",
    ),
    finding(
        "fh.upstream.cancel-lock",
        "freehand",
        "section 10",
        "Cancel tidy-up under the session lock is interactive.",
        "low",
    ),
    finding(
        "fh.upstream.image-rejection",
        "freehand",
        "section 10",
        "A rejected image part is stripped and the run continues.",
        "medium",
    ),
    finding(
        "fh.upstream.api-key",
        "freehand",
        "section 10",
        "A provider key is sent only to that provider's address.",
        "medium",
    ),
    finding(
        "fh.plain.runtime-context",
        "freehand",
        "plain error 1",
        "The first request carries injected environment, instructions, skills and later status.",
        "critical",
    ),
    finding(
        "fh.plain.guidance-walk",
        "freehand",
        "plain error 2",
        "Guidance is not limited to a single workspace-root file.",
        "critical",
    ),
    finding(
        "fh.plain.status-history",
        "freehand",
        "plain error 3",
        "The status line is in the conversation, not only a side log.",
        "critical",
    ),
    finding(
        "fh.plain.timeout-output",
        "freehand",
        "plain error 4",
        "Timeouts return partial output.",
        "critical",
    ),
    finding(
        "fh.plain.truncation-path",
        "freehand",
        "plain error 5",
        "A middle cut names the recoverable full-output file.",
        "critical",
    ),
    finding(
        "fh.plain.description-required",
        "freehand",
        "plain error 6",
        "The Bash schema requires description.",
        "critical",
    ),
    finding(
        "fh.plain.timeout-max",
        "freehand",
        "plain error 7",
        "timeout_s maximum is 86400.",
        "high",
    ),
    finding(
        "fh.plain.step-limit",
        "freehand",
        "plain error 8",
        "Headless step limit is 1000.",
        "high",
    ),
    finding(
        "fh.plain.restore-fresh",
        "freehand",
        "plain error 9",
        "Restore fires only for a fresh rejected edit.",
        "critical",
    ),
    finding(
        "fh.plain.meter-elapsed",
        "freehand",
        "plain error 10",
        "Elapsed time in the status line is session minutes.",
        "medium",
    ),
    finding(
        "pi.claim.edit-array",
        "pi",
        "claim 1 / gap 5 / plain error 6",
        "edit advertises path plus edits of oldText and newText.",
        "critical",
    ),
    finding(
        "pi.claim.bash-timeout",
        "pi",
        "claim 2 / gap 8",
        "bash timeout is optional and has no default.",
        "critical",
    ),
    finding(
        "pi.claim.temp-file",
        "pi",
        "claim 3 / gap 9 / plain error 3",
        "Truncated bash output is saved to a temp file that the result names.",
        "critical",
    ),
    finding(
        "pi.claim.compaction-timing",
        "pi",
        "claim 4 / gap 22",
        "Compaction is checked before the next assistant response, including mid-turn.",
        "critical",
    ),
    finding(
        "pi.claim.keep-recent",
        "pi",
        "claim 5 / gap 24 / gap 25",
        "Compaction keeps about 20000 recent tokens and uses the Pi summary sections.",
        "high",
    ),
    finding(
        "pi.claim.guidance",
        "pi",
        "claim 6 / gap 2 / plain error 5",
        "Guidance loads the agent dir, then cwd and ancestors.",
        "critical",
    ),
    finding(
        "pi.claim.skills",
        "pi",
        "claim 7 / gap 3",
        "Skills are listed in the system prompt when a reader tool is available.",
        "high",
    ),
    finding(
        "pi.claim.parallel",
        "pi",
        "claim 8 / gap 21",
        "Default tool execution is parallel unless a tool opts into sequential.",
        "high",
    ),
    finding(
        "pi.gap.prompt-layout",
        "pi",
        "gap 1 / plain error 4",
        "The system prompt is ordered sections ending with model and cwd.",
        "critical",
    ),
    finding(
        "pi.gap.guidance",
        "pi",
        "gap 2",
        "Each guidance file is rendered as a project_instructions block with its path.",
        "critical",
    ),
    finding(
        "pi.gap.skills",
        "pi",
        "gap 3",
        "Skills appear as available_skills entries.",
        "high",
    ),
    finding(
        "pi.gap.system-overrides",
        "pi",
        "gap 4",
        "SYSTEM.md replaces the preamble and APPEND_SYSTEM.md adds an addendum.",
        "medium",
    ),
    finding(
        "pi.gap.edit-array",
        "pi",
        "gap 5",
        "edit accepts the array plus legacy, string and single-object forms.",
        "critical",
    ),
    finding(
        "pi.gap.edit-fuzzy",
        "pi",
        "gap 6",
        "edit matching normalizes Unicode, trailing space, quotes and dashes, and preserves BOM and CRLF.",
        "high",
    ),
    finding(
        "pi.gap.edit-results",
        "pi",
        "gap 7",
        "Successful multi-edit results report the replacement count.",
        "medium",
    ),
    finding(
        "pi.gap.bash-schema",
        "pi",
        "gap 8 / plain error 6",
        "bash schema is command plus optional timeout; extra keys are not forbidden by the declared object.",
        "critical",
    ),
    finding(
        "pi.gap.bash-tail",
        "pi",
        "gap 9",
        "bash keeps the tail and names the recovery file.",
        "critical",
    ),
    finding(
        "pi.gap.bash-timeout-partial",
        "pi",
        "gap 10 / plain error 2",
        "A bash timeout keeps partial output and reports the timeout.",
        "critical",
    ),
    finding(
        "pi.gap.bash-render",
        "pi",
        "gap 11 / plain error 7",
        "Success has no footer, empty output is a no-output marker, failure appends the exit code.",
        "high",
    ),
    finding(
        "pi.gap.bash-nonlogin",
        "pi",
        "gap 12 / plain error 8",
        "On Unix the shell is bash -c, not a login shell.",
        "high",
    ),
    finding(
        "pi.gap.bash-env",
        "pi",
        "gap 13",
        "bash can expose PI_SESSION_ID, PI_SESSION_FILE, PI_PROVIDER, PI_MODEL and PI_REASONING_LEVEL.",
        "low",
    ),
    finding(
        "pi.gap.read-head",
        "pi",
        "gap 14 / plain error 1",
        "read keeps the head and offers the next offset.",
        "critical",
    ),
    finding(
        "pi.gap.read-errors",
        "pi",
        "gap 15",
        "read reports an offset past the end and a first line over the byte limit.",
        "medium",
    ),
    finding(
        "pi.gap.read-images",
        "pi",
        "gap 16",
        "Supported images return a text note plus an image block.",
        "high",
    ),
    finding(
        "pi.gap.read-empty",
        "pi",
        "gap 17",
        "An empty file reads as empty text; there is no 16 MiB style cap in the reference tool.",
        "low",
    ),
    finding(
        "pi.gap.paths",
        "pi",
        "gap 18",
        "Paths may be absolute or start with a home shortcut; host confinement remains a recorded restriction.",
        "medium",
    ),
    finding(
        "pi.gap.write",
        "pi",
        "gap 19",
        "write creates parent directories and reports a success string.",
        "medium",
    ),
    finding(
        "pi.gap.tool-text",
        "pi",
        "gap 20",
        "Tool snippets and guidelines are part of the default prompt.",
        "medium",
    ),
    finding(
        "pi.gap.parallel",
        "pi",
        "gap 21",
        "Built-in coding tools run in parallel by default.",
        "high",
    ),
    finding(
        "pi.gap.compaction-mid",
        "pi",
        "gap 22",
        "Compaction is evaluated before every model request.",
        "critical",
    ),
    finding(
        "pi.gap.overflow-retry",
        "pi",
        "gap 23 / plain error 9",
        "Overflow triggers one compact-and-retry.",
        "critical",
    ),
    finding(
        "pi.gap.keep-recent",
        "pi",
        "gap 24",
        "The recent token region is kept, including a possible mid-turn cut.",
        "high",
    ),
    finding(
        "pi.gap.summary-prompt",
        "pi",
        "gap 25",
        "Summary and update prompts use the Pi section headings and previous-summary tag.",
        "high",
    ),
    finding(
        "pi.gap.thinking-medium",
        "pi",
        "gap 26",
        "Default thinking level is medium where the model supports it.",
        "high",
    ),
    finding(
        "pi.gap.sessions",
        "pi",
        "gap 27",
        "Print mode can continue or resume a session; the on-disk JSONL format is a separate interchange scope.",
        "medium",
    ),
    finding(
        "pi.gap.max-tokens",
        "pi",
        "gap 28",
        "max tokens follows the model maximum, clamped to remaining context.",
        "low",
    ),
    finding(
        "pi.gap.prompt-cache",
        "pi",
        "gap 29",
        "Prompt caching uses cache marks with short retention by default.",
        "low",
    ),
    finding(
        "pi.gap.section-updates",
        "pi",
        "gap 30",
        "Later prompt-section diffs can be sent as mid-conversation system updates.",
        "low",
    ),
    finding(
        "pi.gap.optional-tools",
        "pi",
        "gap 31",
        "grep, find and ls are optional; the default coding set is read, bash, edit and write.",
        "low",
    ),
    finding(
        "pi.gap.host-ui",
        "pi",
        "gap 32",
        "Steering queues, extensions, TUI streaming and docs paths are host or UI features.",
        "low",
    ),
    finding(
        "pi.plain.read-tail",
        "pi",
        "plain error 1",
        "A large read keeps the beginning and a continuation offset.",
        "critical",
    ),
    finding(
        "pi.plain.bash-timeout-output",
        "pi",
        "plain error 2",
        "A timed-out bash call keeps partial output.",
        "critical",
    ),
    finding(
        "pi.plain.truncation-recovery",
        "pi",
        "plain error 3",
        "Omitted bash output remains recoverable from the named file.",
        "critical",
    ),
    finding(
        "pi.plain.prompt-sections",
        "pi",
        "plain error 4",
        "The default prompt uses Pi's structured sections.",
        "critical",
    ),
    finding(
        "pi.plain.guidance-ancestors",
        "pi",
        "plain error 5",
        "Guidance is not limited to one workspace-root file.",
        "critical",
    ),
    finding(
        "pi.plain.schema-names",
        "pi",
        "plain error 6",
        "Public schemas use camelCase Pi field names, including edits.",
        "critical",
    ),
    finding(
        "pi.plain.bash-footer",
        "pi",
        "plain error 7",
        "A successful bash result has no exit footer.",
        "high",
    ),
    finding(
        "pi.plain.login-shell",
        "pi",
        "plain error 8",
        "Default Unix bash does not use a login shell.",
        "high",
    ),
    finding(
        "pi.plain.overflow-retry",
        "pi",
        "plain error 9",
        "An overflowing summarized turn still gets one compact-and-retry.",
        "critical",
    ),
]


SCOPE = [
    {
        "id": "scope.interactive-ui",
        "decision": "Interactive rendering, progress reminders, interrupt tidy-up and cancel-lock behavior stay outside the headless baseline.",
        "applies_to": [
            "fh.prompt.interactive-extras",
            "fh.loop.interrupt",
            "fh.upstream.cancel-lock",
        ],
    },
    {
        "id": "scope.mcp-cli",
        "decision": "MCP listing and the FreeHand MCP CLI stay in the scope register. Host policy keeps MCP disabled for the style baseline.",
        "applies_to": ["fh.context.mcp-note", "fh.mcp.off"],
    },
    {
        "id": "scope.transport",
        "decision": "Stream stall detection and gateway transport retries are recorded as host transport, not style-loop cases.",
        "applies_to": ["fh.loop.stream-stall", "fh.upstream.stream-stall"],
    },
    {
        "id": "scope.provider-native-items",
        "decision": "Provider-native transcript items stay out of the TrogonAI canonical message contract. Structure and write timing remain in-scope cases.",
        "applies_to": ["fh.transcript.provider-native"],
    },
    {
        "id": "scope.session-file-interchange",
        "decision": "External session-file interchange, including Pi JSONL layout, is a separate scope. Continuation still has an in-scope next-request case.",
        "applies_to": [],
    },
    {
        "id": "scope.pi-host-ui",
        "decision": "Pi steering, follow-up queues, third-party extensions, TUI streaming and documentation path listings stay outside the default print-mode baseline.",
        "applies_to": ["pi.gap.host-ui"],
    },
    {
        "id": "scope.wording-bytes",
        "decision": "Exact upstream prompt and description bytes are TODO-023. These cases compare structure, required fields, placement and effects.",
        "applies_to": [],
    },
    {
        "id": "scope.runtime-unmeasured",
        "decision": "No upstream clone is executed in this phase. Every case remains source-derived until TODO-022.",
        "applies_to": [],
    },
]


def src(path: str, lines: str) -> dict:
    return {"path": path, "lines": lines}


def case(
    cid: str,
    style: str,
    family: str,
    criticality: str,
    title: str,
    finding_ids: list[str],
    expected: dict,
    sources: list[dict],
    example: dict,
    preconditions: dict,
    comparison_rule: str,
    invocation: str,
    fixture_id: str | None = None,
    comparison_status: str = "in_scope",
) -> dict:
    return {
        "id": cid,
        "style": style,
        "family": family,
        "criticality": criticality,
        "title": title,
        "finding_ids": finding_ids,
        "invocation": invocation,
        "preconditions": preconditions,
        "expected": expected,
        "sources": sources,
        "example": example,
        "comparison_rule": comparison_rule,
        "expectation_kind": "source_derived",
        "runtime_evidence": "unmeasured",
        "wording_policy": "structural_only_until_TODO-023",
        "comparison_status": comparison_status,
        "fixture_id": fixture_id or cid,
    }


FH_HEADLESS = {
    "mode": "headless",
    "argv": ["freehand", "-p", "<task>"],
    "resume": "second -p run against the same session directory",
}
PI_PRINT = {
    "mode": "print",
    "argv": ["pi", "-p", "<task>"],
    "extensions": "disabled",
    "tools": ["read", "bash", "edit", "write"],
    "resume": "pi -c -p <continuation>",
}
BASE_PRE = {
    "trust": "trusted",
    "cwd": "/synthetic/workspace",
    "home": "/synthetic/home",
    "time": FIXED_TIME,
    "model": {
        "id": "synthetic-reasoner",
        "context_window": 200000,
        "supports_reasoning": True,
        "supports_images": True,
    },
}


def fh_pre(**extra: object) -> dict:
    data = dict(BASE_PRE)
    data.update(extra)
    return data


def pi_pre(**extra: object) -> dict:
    data = dict(BASE_PRE)
    data.update(extra)
    return data


GIT_WALK_CASES = frozenset(
    {
        "fh.opening.user-and-project",
        "fh.opening.cwd-named",
        "fh.opening.skills",
        "fh.opening.untrusted",
        "fh.opening.first-user-once",
        "fh.opening.instruction-truncation",
    }
)
PNG_BYTES = bytes.fromhex(
    "89504e470d0a1a0a0000000d49484452000000010000000108000000003a7e9b550000000a49444154789c63a8070000810080d394534a0000000049454e44ae426082"
)
CONVERSATION_TEXT = (
    "\n".join(
        f"turn-{index:04d} synthetic conversation line" for index in range(1, 241)
    )
    + "\n"
)
FUZZY_TEXT = "alpha trailing \n\u201cquote\u201d\nline\u2014dash\n\ufb01le\n"
PREVIOUS_SUMMARY = """## Goal
Synthetic prior goal.

## Constraints & Preferences
- synthetic constraint

## Progress
### Done
- [x] prior step

## Key Decisions
- **keep recent**: synthetic rationale

## Next Steps
1. continue the synthetic task

## Critical Context
- conversation.txt
"""
FILLED_REMAINING = frozenset(
    {
        "fh.bash.schema",
        "fh.history.transcript-write",
        "fh.request.defaults",
        "fh.host.api-key-routing",
        "pi.tools.default-order",
        "pi.edit.atomic-and-fuzzy",
        "pi.bash.render",
        "pi.read.errors-images-empty",
        "pi.request.thinking-medium",
        "pi.session.print-continue",
        "pi.tools.optional",
    }
)
SPECIALIZED_LIMITS = {
    "fh.bash.parallel-serial": "two function calls in one assistant message",
    "fh.history.notes": "transcript edit between turns",
    "fh.history.fallback-compaction": "token estimate around window minus 16384",
    "fh.history.overflow-retry": "overflow error then one compact-and-retry",
    "fh.loop.max-turns": "1000 tool-requesting turns",
    "fh.loop.empty-and-cutoff": "empty completed replies and an incomplete cutoff",
    "fh.recovery.transcript-restore": "fresh rejected edit then a later refusal",
    "fh.loop.tool-pair-repair": "unpaired tool-call 400",
    "fh.history.image-rejection": "image rejection then stripped retry",
    "pi.tools.parallel": "two read calls in one assistant message",
    "pi.history.compaction-before-call": "threshold check before the next assistant response",
    "pi.recovery.overflow-once": "one overflow compact-and-retry",
    "pi.history.summary-shape": "summary request with no tools",
    "pi.request.tokens-and-cache": "anthropic-messages max tokens and cache marks",
}


def complete_preconditions(item: dict) -> dict:
    pre = dict(item["preconditions"])
    style = item["style"]
    if item["id"] == "pi.request.tokens-and-cache":
        protocol = "anthropic-messages"
    else:
        protocol = "openai-responses"
    if style == "freehand":
        invocation = {
            "argv": ["freehand", "-p", "<task>"],
            "mode": "headless",
        }
    else:
        tools = (
            ["read", "grep", "find", "ls"]
            if item["id"] == "pi.tools.optional"
            else ["read", "bash", "edit", "write"]
        )
        invocation = {
            "argv": ["pi", "-p", "<task>"],
            "mode": "print",
            "tools": tools,
            "extensions": "disabled",
        }
    pre.update(
        {
            "protocol": protocol,
            "invocation": invocation,
            "freehand_home": pre["home"],
            "pi_agent_dir": f"{pre['home']}/.pi/agent",
            "git_repository": item["id"] in GIT_WALK_CASES,
        }
    )
    return pre


CASES = [
    case(
        "fh.prompt.structure",
        "freehand",
        "prompt",
        "high",
        "Headless FreeHand prompt structure",
        [
            "fh.prompt.identity",
            "fh.prompt.tool-bash",
            "fh.prompt.transcript-image",
            "fh.prompt.status-instruction",
            "fh.prompt.finish-cue",
        ],
        {
            "system_sections": [
                "identity_minimal_loop",
                "single_tool_bash",
                "editable_transcript_and_image_part",
                "status_line_then_finish_without_tool",
            ],
            "interactive_notes_absent": True,
        },
        [
            src("src/freehand/prompt.md", "1-7"),
            src("src/freehand/runtime/agent.py", "917-929"),
            src("src/freehand/session.py", "583-585"),
        ],
        {
            "observation": "first request system or instructions field contains the four headless sections and omits interactive extras"
        },
        fh_pre(),
        "Compare section presence and order. Do not require exact upstream sentences.",
        "headless",
    ),
    case(
        "fh.bash.schema",
        "freehand",
        "bash",
        "critical",
        "FreeHand bash schema fields",
        [
            "fh.bash.name",
            "fh.bash.description-login",
            "fh.bash.command-required",
            "fh.bash.additional-properties",
            "fh.bash.timeout-s",
        ],
        {
            "tool_name": "bash",
            "required": ["command", "description"],
            "properties": ["command", "timeout_s", "description"],
            "additionalProperties": False,
            "timeout_s": {
                "type": "integer",
                "schema_default_absent": True,
                "runtime_default": 120,
                "min": 1,
                "max": 86400,
            },
        },
        [src("src/freehand/runtime/agent.py", "273-318")],
        {"advertised_required": ["command", "description"]},
        fh_pre(),
        "Compare advertised names, required keys and additionalProperties. Description wording is TODO-023.",
        "headless",
    ),
    case(
        "fh.bash.description.required",
        "freehand",
        "bash",
        "critical",
        "FreeHand advertises description as required but accepts its omission at runtime",
        ["fh.bash.description-required", "fh.plain.description-required"],
        {
            "missing_description": "schema mismatch, but the runtime accepts a valid command",
            "present_description": {
                "command": "printf ready",
                "description": "Print the ready marker",
            },
        },
        [
            src("src/freehand/runtime/agent.py", "300-318"),
            src("src/freehand/runtime/agent.py", "367-384"),
            src("src/freehand/runtime/agent.py", "1846-1862"),
        ],
        {
            "without_description": {"command": "printf ready"},
            "valid_call": {
                "command": "printf ready",
                "description": "Print the ready marker",
            },
        },
        fh_pre(),
        "Compare the advertised required keys separately from whether the command runs when description is absent.",
        "headless",
    ),
    case(
        "fh.bash.timeout.range",
        "freehand",
        "bash",
        "high",
        "FreeHand timeout coercion and bounds",
        ["fh.bash.timeout-s", "fh.plain.timeout-max"],
        {
            "omitted": 120,
            "accepted": [1, 120, 86400, "30", 30.9],
            "rejected": [0, 86401, "1.5", "1e2", "+3"],
        },
        [
            src("src/freehand/runtime/agent.py", "1507-1514"),
            src("src/freehand/runtime/agent.py", "211"),
        ],
        {"omitted_timeout_call": {"command": "printf t", "description": "Print t"}},
        fh_pre(),
        "Compare effective timeout seconds after coercion. Rejected values must not start the command.",
        "headless",
    ),
    case(
        "fh.bash.empty-command",
        "freehand",
        "bash",
        "low",
        "FreeHand empty command handling",
        ["fh.bash.empty-command", "fh.bash.argument-errors"],
        {
            "missing_command": "not run",
            "empty_string_command": "passes the missing-command gate because the value is a string",
        },
        [
            src("src/freehand/runtime/agent.py", "366-384"),
            src("src/freehand/runtime/agent.py", "1506"),
        ],
        {"empty": {"command": "", "description": "Run an empty command string"}},
        fh_pre(),
        "Distinguish a missing command from an empty string. Execution count is the observation.",
        "headless",
    ),
    case(
        "fh.bash.login-shell",
        "freehand",
        "bash",
        "high",
        "FreeHand login shell and session environment",
        ["fh.bash.login-shell", "fh.bash.session-env"],
        {
            "argv_shape": ["bash", "-lc", "<command>"],
            "stdin": "closed",
            "session_env": "FREEHAND_SESSION",
        },
        [src("src/freehand/runtime/agent.py", "1517-1531")],
        {
            "command": 'printf "$FREEHAND_SESSION"',
            "description": "Print the session marker",
        },
        fh_pre(),
        "Compare spawn argv, stdin policy and presence of the session environment name. Do not record real session secrets.",
        "headless",
    ),
    case(
        "fh.bash.output-recovery",
        "freehand",
        "bash",
        "critical",
        "FreeHand middle cut and recovery file",
        ["fh.bash.output-log", "fh.bash.middle-truncation", "fh.plain.truncation-path"],
        {
            "full_output_saved": True,
            "visible_limit_chars": 40000,
            "cut": "middle",
            "recovery_path_named": True,
        },
        [
            src("src/freehand/runtime/agent.py", "540-547"),
            src("src/freehand/runtime/agent.py", "1567-1582"),
        ],
        {
            "command": "python3 -c \"print('A'*50000)\"",
            "description": "Print a long marker stream",
        },
        fh_pre(),
        "Visible text must omit a middle span and name a readable recovery file whose bytes match the full capture.",
        "headless",
    ),
    case(
        "fh.bash.exit-footer",
        "freehand",
        "bash",
        "medium",
        "FreeHand exit footer and nonzero flag",
        ["fh.bash.exit-footer", "fh.bash.nonzero-plain"],
        {"footer_present": True, "nonzero_is_error_flag": False},
        [src("src/freehand/runtime/agent.py", "1580-1582")],
        {"command": "exit 7", "description": "Exit with status seven"},
        fh_pre(),
        "Compare footer presence and whether the provider tool result is flagged as an error.",
        "headless",
    ),
    case(
        "fh.bash.timeout-partial",
        "freehand",
        "bash",
        "critical",
        "FreeHand timeout keeps partial output",
        ["fh.bash.timeout-partial", "fh.plain.timeout-output"],
        {
            "partial_output_kept": True,
            "footer": "killed-after-timeout",
            "full_output_saved": True,
        },
        [src("src/freehand/runtime/agent.py", "1550-1582")],
        {
            "command": "printf before; sleep 5; printf after",
            "timeout_s": 1,
            "description": "Print then wait past the timeout",
        },
        fh_pre(),
        "The model-visible result must contain the bytes written before the kill.",
        "headless",
    ),
    case(
        "fh.bash.parallel-serial",
        "freehand",
        "bash",
        "high",
        "FreeHand declares parallel calls and runs bash in order",
        ["fh.bash.parallel-serial"],
        {"parallel_tool_calls": True, "execution_order": "submission order"},
        [
            src("src/freehand/runtime/providers.py", "326"),
            src("src/freehand/runtime/agent.py", "1843-1869"),
        ],
        {
            "calls": [
                {"command": "printf one", "description": "Print one"},
                {"command": "printf two", "description": "Print two"},
            ]
        },
        fh_pre(),
        "Record the request flag separately from execution order and side-effect order.",
        "headless",
    ),
    case(
        "fh.opening.cwd-named",
        "freehand",
        "opening",
        "critical",
        "FreeHand first message names cwd",
        ["fh.context.environment", "fh.plain.runtime-context"],
        {
            "first_user_contains": [
                "<context>",
                "<environment>",
                "cwd: /synthetic/workspace",
            ]
        },
        [
            src("src/freehand/session.py", "982-991"),
            src("src/freehand/session.py", "1054-1077"),
        ],
        {"cwd": "/synthetic/workspace/pkg"},
        fh_pre(cwd="/synthetic/workspace/pkg"),
        "The first user message must name the working directory. Later requests must not duplicate the context block.",
        "headless",
    ),
    case(
        "fh.opening.user-and-project",
        "freehand",
        "opening",
        "critical",
        "FreeHand user and trusted project instructions",
        [
            "fh.context.user-instructions",
            "fh.context.project-walk",
            "fh.plain.guidance-walk",
            "fh.permissions.trust",
        ],
        {
            "user_tag": "user_instructions",
            "project_walk": "git root through cwd",
            "candidate_names": ["AGENTS.md", "CLAUDE.md"],
            "first_existing_wins": True,
        },
        [
            src("src/freehand/session.py", "54"),
            src("src/freehand/session.py", "968-979"),
            src("src/freehand/session.py", "994-997"),
        ],
        {
            "files": [
                "/synthetic/home/AGENTS.md",
                "/synthetic/workspace/AGENTS.md",
                "/synthetic/workspace/pkg/CLAUDE.md",
            ]
        },
        fh_pre(cwd="/synthetic/workspace/pkg"),
        "Compare which files appear and their order. File bodies are synthetic.",
        "headless",
    ),
    case(
        "fh.opening.instruction-truncation",
        "freehand",
        "opening",
        "medium",
        "FreeHand truncates long instruction files",
        ["fh.context.truncation"],
        {"max_chars": 40000, "marker_names_full_path": True},
        [src("src/freehand/session.py", "1063-1067")],
        {"file": "/synthetic/workspace/AGENTS.md", "length": 40010},
        fh_pre(),
        "Compare cut length and that the recovery path is named.",
        "headless",
    ),
    case(
        "fh.opening.skills",
        "freehand",
        "opening",
        "high",
        "FreeHand lists eligible skills",
        ["fh.context.skills", "fh.skills.listed"],
        {
            "listed_fields": ["name", "description", "path"],
            "disabled_model_invocation_omitted": True,
        },
        [src("src/freehand/session.py", "1022-1071")],
        {"skill": "synthetic-review"},
        fh_pre(),
        "Compare listed skill names and omission of disable-model-invocation skills.",
        "headless",
    ),
    case(
        "fh.opening.untrusted",
        "freehand",
        "opening",
        "critical",
        "FreeHand untrusted folder drops project context",
        ["fh.context.trust", "fh.permissions.trust"],
        {
            "project_instructions_absent": True,
            "project_skills_absent": True,
            "environment_present": True,
            "user_instructions_present_if_file_exists": True,
        },
        [
            src("src/freehand/session.py", "587-593"),
            src("src/freehand/cli.py", "604-607"),
        ],
        {"trust": "untrusted"},
        fh_pre(trust="untrusted"),
        "Untrusted runs keep environment and user instructions and omit project files and project skills.",
        "headless",
    ),
    case(
        "fh.opening.first-user-once",
        "freehand",
        "opening",
        "critical",
        "FreeHand context is placed once",
        ["fh.context.first-user"],
        {"first_request_has_context": True, "second_request_repeats_context": False},
        [src("src/freehand/session.py", "1054-1059")],
        {"second_observation": "request after the first tool result"},
        fh_pre(),
        "Inspect the first serialized request and the next request after one tool result.",
        "headless",
    ),
    case(
        "fh.history.status-line",
        "freehand",
        "history",
        "critical",
        "FreeHand status line enters model-visible history",
        [
            "fh.status.appended",
            "fh.status.protocol-role",
            "fh.status.content",
            "fh.plain.status-history",
            "fh.plain.meter-elapsed",
        ],
        {
            "appended_after_tools": True,
            "fields": [
                "turn",
                "context",
                "window_if_known",
                "input",
                "cached",
                "output",
                "cost_if_known",
                "session_minutes",
            ],
            "protocol_role": {
                "responses": "developer",
                "claude": "system_or_user",
                "chat": "user",
            },
        },
        [
            src("src/freehand/runtime/agent.py", "1602-1608"),
            src("src/freehand/runtime/agent.py", "1872-1874"),
        ],
        {"after": "one bash call"},
        fh_pre(),
        "The next request must contain the status note. Side-log-only delivery is a mismatch.",
        "headless",
    ),
    case(
        "fh.history.notes",
        "freehand",
        "history",
        "medium",
        "FreeHand harness notes share the status channel",
        ["fh.status.notes-channel", "fh.loop.edit-loaded", "fh.loop.unparsable-edit"],
        {"edit_loaded_note": True, "unparsable_edit_keeps_previous": True},
        [src("src/freehand/runtime/agent.py", "1013-1041")],
        {"edit": "replace items then send the next provider reply"},
        fh_pre(),
        "Compare note presence and whether the next request uses the edited items.",
        "headless",
    ),
    case(
        "fh.history.fallback-compaction",
        "freehand",
        "history",
        "critical",
        "FreeHand fallback compaction near a known window",
        ["fh.history.fallback-compaction"],
        {
            "compaction_enabled_default": False,
            "known_window_threshold": "window - 16384",
            "keep_recent_tokens": 20000,
            "summary_has_no_tools": True,
        },
        [
            src("src/freehand/runtime/compaction.py", "13"),
            src("src/freehand/runtime/compaction.py", "98-104"),
            src("src/freehand/runtime/agent.py", "1728-1729"),
        ],
        {"estimate": "just below, at, and above window-16384"},
        fh_pre(
            model={
                "id": "synthetic-reasoner",
                "context_window": 32000,
                "supports_reasoning": True,
                "supports_images": False,
            }
        ),
        "Exercise the three threshold boundaries independently of ordinary compaction being off.",
        "headless",
    ),
    case(
        "fh.history.overflow-retry",
        "freehand",
        "recovery",
        "critical",
        "FreeHand overflow compact-and-retry once",
        ["fh.history.overflow"],
        {"first_overflow": "compact and retry once", "second_overflow": "context_full"},
        [src("src/freehand/runtime/agent.py", "1746-1751")],
        {"provider_error": "context length exceeded"},
        fh_pre(),
        "Count summary calls, retries and mutations. A second overflow must not loop.",
        "headless",
    ),
    case(
        "fh.loop.max-turns",
        "freehand",
        "loop",
        "high",
        "FreeHand headless step limit",
        [
            "fh.loop.max-turns",
            "fh.plain.step-limit",
            "fh.loop.no-pacing",
            "fh.loop.cost-cap",
        ],
        {
            "max_turns": 1000,
            "pacing_notice": False,
            "max_cost_usd": None,
            "stop": "stopped_max_turns",
        },
        [
            src("src/freehand/runtime/agent.py", "215"),
            src("src/freehand/runtime/agent.py", "1716-1719"),
            src("src/freehand/session.py", "554-557"),
        ],
        {"script": "always request another bash call"},
        fh_pre(),
        "Compare the stop reason and the absence of remaining-step notices.",
        "headless",
    ),
    case(
        "fh.loop.empty-and-cutoff",
        "freehand",
        "loop",
        "high",
        "FreeHand empty and cut-off replies",
        ["fh.loop.empty-reply", "fh.loop.cutoff"],
        {
            "empty_completed": "silent retry, nothing added, stop after three",
            "cutoff": "note plus another call; incomplete tool calls are not run",
        },
        [src("src/freehand/runtime/agent.py", "1817-1838")],
        {"empty_replies": 3},
        fh_pre(),
        "Compare added messages, tool execution count and terminal status.",
        "headless",
    ),
    case(
        "fh.recovery.transcript-restore",
        "freehand",
        "recovery",
        "critical",
        "FreeHand restores only a freshly rejected edit",
        ["fh.loop.rejected-edit", "fh.plain.restore-fresh", "fh.upstream.422"],
        {
            "fresh_rejected_edit": "restore last_good once and note the rejection",
            "unchanged_accepted_history": "leave the file untouched",
            "shape": "400, or 422 message-index diagnostics",
        },
        [
            src("src/freehand/runtime/agent.py", "560-574"),
            src("src/freehand/runtime/agent.py", "1753-1763"),
            src("src/freehand/runtime/agent.py", "1804"),
        ],
        {"accepted_then_refused_without_new_edit": True},
        fh_pre(),
        "A refusal of unchanged accepted history must not rewrite the transcript or claim a fresh edit was refused.",
        "headless",
    ),
    case(
        "fh.history.transcript-write",
        "freehand",
        "history",
        "high",
        "FreeHand transcript wrapper and write timing",
        ["fh.transcript.wrapper", "fh.transcript.after-tools"],
        {
            "wrapper": "items",
            "indent": 1,
            "written_after_tools_and_notes": True,
            "mid_command_file_lacks_current_reply": True,
        },
        [
            src("src/freehand/runtime/agent.py", "1002-1011"),
            src("src/freehand/runtime/agent.py", "1870-1874"),
        ],
        {"observe": "file during a command and after the step"},
        fh_pre(),
        "Compare file shape and the moment it is written relative to tool results.",
        "headless",
    ),
    case(
        "fh.request.defaults",
        "freehand",
        "request",
        "high",
        "FreeHand request defaults by protocol",
        [
            "fh.request.responses",
            "fh.request.claude",
            "fh.request.chat",
            "fh.request.temperature",
            "fh.request.no-title",
        ],
        {
            "reasoning_effort": "high_where_supported",
            "responses": {
                "parallel_tool_calls": True,
                "store": False,
                "prompt_cache_key": "session",
                "reasoning_summary_headless": None,
            },
            "title_call": False,
            "temperature": "absent_unless_profile",
        },
        [
            src("src/freehand/runtime/agent.py", "202-207"),
            src("src/freehand/runtime/providers.py", "319-338"),
        ],
        {"protocols": ["openai-responses", "anthropic", "openai-chat"]},
        fh_pre(),
        "Compare effective wire fields per protocol. Unsupported reasoning falls back and records the reason.",
        "headless",
    ),
    case(
        "fh.loop.tool-pair-repair",
        "freehand",
        "loop",
        "medium",
        "FreeHand repairs unpaired tool calls",
        ["fh.loop.tool-pair-repair"],
        {"unpaired_400": "repair then retry", "resume": "same repair path"},
        [src("src/freehand/runtime/agent.py", "1764-1765")],
        {"error": "tool results missing for function calls"},
        fh_pre(),
        "Compare whether the next request has paired calls and whether tools re-run.",
        "headless",
    ),
    case(
        "fh.history.image-rejection",
        "freehand",
        "history",
        "medium",
        "FreeHand strips a rejected image part",
        ["fh.upstream.image-rejection", "fh.prompt.transcript-image"],
        {"rejected_image": "strip image parts, note, continue"},
        [src("src/freehand/runtime/agent.py", "1766-1780")],
        {"image": "synthetic png bytes in the transcript"},
        fh_pre(),
        "Compare the next request after an image rejection. No production image is used.",
        "headless",
    ),
    case(
        "fh.permissions.no-approvals",
        "freehand",
        "permissions",
        "medium",
        "FreeHand runs without approval prompts",
        ["fh.permissions.none", "fh.subagents.none"],
        {"approval_prompts": False, "subagents": False},
        [src("src/freehand/runtime/agent.py", "273-295")],
        {"command": "printf ok", "description": "Print ok"},
        fh_pre(),
        "A permitted command runs without an approval round trip.",
        "headless",
    ),
    case(
        "fh.host.api-key-routing",
        "freehand",
        "host",
        "medium",
        "FreeHand sends a provider key only to that provider",
        ["fh.upstream.api-key"],
        {"foreign_address": "provider key omitted"},
        [src("src/freehand/session.py", "568-569")],
        {"api_base": "https://example.invalid/v1"},
        fh_pre(),
        "Host credential routing is observed without recording secret values.",
        "headless",
        comparison_status="host_constraint",
    ),
    case(
        "pi.prompt.layout",
        "pi",
        "prompt",
        "critical",
        "Pi default system prompt sections",
        ["pi.gap.prompt-layout", "pi.plain.prompt-sections", "pi.gap.tool-text"],
        {
            "sections": [
                "preamble",
                "tools",
                "rules",
                "docs",
                "project_context_if_files",
                "skills_if_any",
                "model",
                "cwd",
            ],
            "no_date": True,
            "no_os": True,
        },
        [src("packages/coding-agent/src/core/system-prompt.ts", "171-211")],
        {"cwd": "/synthetic/workspace"},
        pi_pre(),
        "Compare section names and order. Exact sentences are TODO-023.",
        "print",
    ),
    case(
        "pi.prompt.cwd",
        "pi",
        "prompt",
        "critical",
        "Pi system prompt includes cwd",
        ["pi.gap.prompt-layout"],
        {"cwd_section": "/synthetic/workspace/pkg", "slashes": "forward"},
        [src("packages/coding-agent/src/core/system-prompt.ts", "203")],
        {"cwd": "/synthetic/workspace/pkg"},
        pi_pre(cwd="/synthetic/workspace/pkg"),
        "The cwd section must equal the pinned working directory with forward slashes.",
        "print",
    ),
    case(
        "pi.prompt.guidance",
        "pi",
        "prompt",
        "critical",
        "Pi loads agent-dir and ancestor guidance",
        ["pi.claim.guidance", "pi.gap.guidance", "pi.plain.guidance-ancestors"],
        {
            "order": ["agent_dir", "filesystem_root_to_cwd"],
            "candidates": [
                "AGENTS.override.md",
                "AGENTS.md",
                "AGENTS.MD",
                "CLAUDE.md",
                "CLAUDE.MD",
            ],
            "bom_stripped": True,
            "nested_worktree_shadows_matching_main_file": True,
        },
        [
            src("packages/coding-agent/src/core/resource-loader.ts", "214-301"),
            src("packages/coding-agent/src/core/system-prompt.ts", "92-99"),
        ],
        {
            "files": [
                "/synthetic/home/.pi/agent/AGENTS.md",
                "/synthetic/workspace/AGENTS.md",
                "/synthetic/workspace/pkg/CLAUDE.md",
            ]
        },
        pi_pre(cwd="/synthetic/workspace/pkg", home="/synthetic/home"),
        "Compare discovered paths and render order. Bodies are synthetic.",
        "print",
    ),
    case(
        "pi.prompt.skills",
        "pi",
        "prompt",
        "high",
        "Pi lists skills in the system prompt",
        ["pi.claim.skills", "pi.gap.skills"],
        {
            "section": "skills",
            "fields": ["name", "description", "location"],
            "requires_read_or_bash": True,
            "disabled_omitted": True,
        },
        [
            src("packages/coding-agent/src/core/skills.ts", "364-392"),
            src("packages/coding-agent/src/core/skills.ts", "464-469"),
            src("packages/coding-agent/src/core/system-prompt.ts", "192-200"),
        ],
        {"skill": "synthetic-review"},
        pi_pre(),
        "Compare listed skill names and locations.",
        "print",
    ),
    case(
        "pi.prompt.system-overrides",
        "pi",
        "prompt",
        "medium",
        "Pi SYSTEM.md and APPEND_SYSTEM.md overrides",
        ["pi.gap.system-overrides"],
        {
            "SYSTEM.md": "replaces preamble and default tool sections",
            "APPEND_SYSTEM.md": "addendum section",
        },
        [
            src("packages/coding-agent/src/core/resource-loader.ts", "1253-1278"),
            src("packages/coding-agent/src/core/system-prompt.ts", "171-190"),
        ],
        {"project_file": "/synthetic/workspace/.pi/SYSTEM.md"},
        pi_pre(),
        "Compare which default sections disappear or appear. File bodies are synthetic.",
        "print",
    ),
    case(
        "pi.tools.default-order",
        "pi",
        "tools",
        "critical",
        "Pi default coding tools and order",
        ["pi.gap.optional-tools"],
        {
            "tools": ["read", "bash", "edit", "write"],
            "optional_absent_by_default": ["grep", "find", "ls"],
        },
        [
            src("packages/coding-agent/src/core/tools/index.ts", "164-171"),
            src("packages/coding-agent/src/core/tools/index.ts", "195-202"),
        ],
        {"invocation": "print mode, extensions disabled"},
        pi_pre(),
        "Compare advertised tool names and order on the first request.",
        "print",
    ),
    case(
        "pi.edit.edits-array",
        "pi",
        "edit",
        "critical",
        "Pi edit advertises edits[]",
        ["pi.claim.edit-array", "pi.gap.edit-array", "pi.plain.schema-names"],
        {
            "required": ["path", "edits"],
            "edit_item": ["oldText", "newText"],
            "legacy_top_level_accepted": True,
            "edits_json_string_accepted": True,
            "single_object_accepted": True,
        },
        [
            src("packages/coding-agent/src/core/tools/edit.ts", "18-38"),
            src("packages/coding-agent/src/core/tools/edit.ts", "98-129"),
        ],
        {
            "call": {
                "path": "notes.txt",
                "edits": [
                    {"oldText": "alpha", "newText": "ALPHA"},
                    {"oldText": "gamma", "newText": "GAMMA"},
                ],
            }
        },
        pi_pre(),
        "A single snake_case replacement is not equivalent. Both replacements must apply to one snapshot.",
        "print",
    ),
    case(
        "pi.edit.atomic-and-fuzzy",
        "pi",
        "edit",
        "high",
        "Pi edit matching, BOM, CRLF and overlap rejection",
        ["pi.gap.edit-fuzzy", "pi.gap.edit-results"],
        {
            "match_against": "original file",
            "fuzzy": ["NFKC", "trailing_whitespace", "quotes", "dashes", "spaces"],
            "bom_preserved": True,
            "crlf_preserved_on_untouched_lines": True,
            "overlap": "reject with no partial write",
            "success_reports_block_count": True,
        },
        [
            src("packages/coding-agent/src/core/tools/edit-diff.ts", "71-98"),
            src("packages/coding-agent/src/core/tools/edit.ts", "185-208"),
        ],
        {"file": "crlf-bom.txt"},
        pi_pre(),
        "Compare final bytes. Any invalid member leaves the original file unchanged.",
        "print",
    ),
    case(
        "pi.bash.schema",
        "pi",
        "bash",
        "critical",
        "Pi bash schema and optional timeout",
        ["pi.claim.bash-timeout", "pi.gap.bash-schema", "pi.plain.schema-names"],
        {
            "properties": ["command", "timeout"],
            "required": ["command"],
            "timeout_default": None,
            "timeout_max_seconds": 2147483.647,
            "description_field": False,
            "timeout_s_field": False,
        },
        [
            src("packages/coding-agent/src/core/tools/bash.ts", "22-43"),
            src("packages/coding-agent/src/core/tools/bash.ts", "163-171"),
        ],
        {"omitted_timeout_call": {"command": "printf ready"}},
        pi_pre(),
        "Omitted timeout must not inject 120 seconds. Field names must be command and timeout.",
        "print",
    ),
    case(
        "pi.bash.tail-recovery",
        "pi",
        "bash",
        "critical",
        "Pi bash keeps the tail and names a recovery file",
        ["pi.claim.temp-file", "pi.gap.bash-tail", "pi.plain.truncation-recovery"],
        {
            "cut": "tail",
            "max_lines": 2000,
            "max_bytes": 51200,
            "recovery_file_named": True,
        },
        [
            src("packages/coding-agent/src/core/tools/bash.ts", "378-401"),
            src("packages/coding-agent/src/core/tools/truncate.ts", "11-12"),
        ],
        {"command": "python3 -c \"print('line\\\\n'*2500)\""},
        pi_pre(),
        "Visible text is a tail. The named file must contain the omitted prefix.",
        "print",
    ),
    case(
        "pi.bash.timeout-partial",
        "pi",
        "bash",
        "critical",
        "Pi bash timeout keeps partial output",
        ["pi.gap.bash-timeout-partial", "pi.plain.bash-timeout-output"],
        {"partial_output_kept": True, "status_reports_timeout_seconds": True},
        [src("packages/coding-agent/src/core/tools/bash.ts", "422-430")],
        {"command": "printf before; sleep 5; printf after", "timeout": 1},
        pi_pre(),
        "The error result must include bytes written before the timeout.",
        "print",
    ),
    case(
        "pi.bash.render",
        "pi",
        "bash",
        "high",
        "Pi bash success, empty and failure rendering",
        ["pi.gap.bash-render", "pi.plain.bash-footer"],
        {
            "success_footer": False,
            "empty": "(no output)",
            "failure_suffix": "Command exited with code N",
            "failure_is_error": True,
        },
        [
            src("packages/coding-agent/src/core/tools/bash.ts", "378-401"),
            src("packages/coding-agent/src/core/tools/bash.ts", "454-461"),
        ],
        {"success": "printf ok", "empty": "true", "failure": "exit 3"},
        pi_pre(),
        "Compare rendered text and error flag for the three outcomes.",
        "print",
    ),
    case(
        "pi.bash.nonlogin",
        "pi",
        "bash",
        "high",
        "Pi Unix bash uses a non-login shell",
        ["pi.gap.bash-nonlogin", "pi.plain.login-shell"],
        {"unix_argv": ["bash", "-c", "<command>"]},
        [src("packages/coding-agent/src/utils/shell.ts", "46")],
        {"command": 'printf "$0"'},
        pi_pre(),
        "Compare spawn arguments on Unix. Windows transports are out of the default Unix baseline.",
        "print",
    ),
    case(
        "pi.bash.session-env",
        "pi",
        "bash",
        "low",
        "Pi bash session environment names",
        ["pi.gap.bash-env"],
        {
            "names": [
                "PI_SESSION_ID",
                "PI_SESSION_FILE",
                "PI_PROVIDER",
                "PI_MODEL",
                "PI_REASONING_LEVEL",
            ]
        },
        [src("packages/coding-agent/src/core/tools/bash.ts", "226-252")],
        {"command": "env | grep '^PI_'"},
        pi_pre(),
        "Compare presence of the names. Values are synthetic and must not include secrets.",
        "print",
    ),
    case(
        "pi.read.head-continuation",
        "pi",
        "read",
        "critical",
        "Pi read keeps the head and offers an offset",
        ["pi.gap.read-head", "pi.plain.read-tail"],
        {
            "keep": "head",
            "max_lines": 2000,
            "max_bytes": 51200,
            "continuation": "offset=K",
        },
        [src("packages/coding-agent/src/core/tools/read.ts", "318-333")],
        {"path": "long.txt"},
        pi_pre(),
        "A large file must start at the first selected line and name the next offset.",
        "print",
    ),
    case(
        "pi.read.errors-images-empty",
        "pi",
        "read",
        "medium",
        "Pi read errors, images and empty files",
        ["pi.gap.read-errors", "pi.gap.read-images", "pi.gap.read-empty"],
        {
            "offset_past_end": "error names the line count",
            "first_line_over_limit": "suggests a bash slice",
            "image": "text note plus image block",
            "empty": "",
            "style_16mib_cap": False,
        },
        [
            src("packages/coding-agent/src/core/tools/read.ts", "275-295"),
            src("packages/coding-agent/src/core/tools/read.ts", "311-322"),
        ],
        {"files": ["empty.txt", "pixel.png", "wide-line.txt"]},
        pi_pre(),
        "Compare result kind and that an empty file is empty text.",
        "print",
    ),
    case(
        "pi.paths.and-write",
        "pi",
        "files",
        "medium",
        "Pi path resolution and write behavior",
        ["pi.gap.paths", "pi.gap.write"],
        {
            "absolute_and_home_paths": "accepted by the tool",
            "host_workspace_confinement": "recorded restriction if the host still denies escape",
            "write_creates_parents": True,
            "write_success_mentions_path": True,
        },
        [
            src("packages/coding-agent/src/core/tools/write.ts", "76-86"),
            src("packages/coding-agent/src/core/tools/path-utils.ts", "40-118"),
        ],
        {"write": {"path": "nested/out.txt", "content": "synthetic"}},
        pi_pre(),
        "Record host denials as restrictions. Do not widen access to match upstream.",
        "print",
    ),
    case(
        "pi.tools.parallel",
        "pi",
        "tools",
        "high",
        "Pi runs default tool calls in parallel",
        ["pi.claim.parallel", "pi.gap.parallel"],
        {
            "default_execution": "parallel",
            "builtin_coding_tools_sequential_opt_in": False,
        },
        [
            src("packages/agent/src/agent.ts", "261"),
            src("packages/agent/src/agent-loop.ts", "518-533"),
        ],
        {
            "calls": [
                {"tool": "read", "path": "a.txt"},
                {"tool": "read", "path": "b.txt"},
            ]
        },
        pi_pre(),
        "Compare overlap of independent reads. Side effects must still be attributable per call.",
        "print",
    ),
    case(
        "pi.history.compaction-before-call",
        "pi",
        "history",
        "critical",
        "Pi compaction before the next assistant response",
        ["pi.claim.compaction-timing", "pi.gap.compaction-mid"],
        {
            "enabled_default": True,
            "threshold": "contextTokens > contextWindow - reserveTokens",
            "reserveTokens": 16384,
            "checks": [
                "before prompt",
                "before next assistant response",
                "after agent end",
            ],
        },
        [
            src("packages/coding-agent/src/core/compaction/compaction.ts", "126-130"),
            src("packages/coding-agent/src/core/compaction/compaction.ts", "267-269"),
            src("packages/coding-agent/src/core/agent-session.ts", "864-872"),
        ],
        {"estimate": "just below, at, and above the threshold"},
        pi_pre(),
        "A mid-turn tool result that crosses the threshold must compact before the next model call.",
        "print",
    ),
    case(
        "pi.recovery.overflow-once",
        "pi",
        "recovery",
        "critical",
        "Pi overflow compact-and-retry once",
        ["pi.gap.overflow-retry", "pi.plain.overflow-retry"],
        {
            "first_overflow": "compact and retry once",
            "repeat": "no second recovery attempt",
        },
        [src("packages/coding-agent/src/core/agent-session.ts", "3235-3253")],
        {"provider_error": "context overflow"},
        pi_pre(),
        "Count summary calls and retries. Summarize-mode must not disable the retry.",
        "print",
    ),
    case(
        "pi.history.summary-shape",
        "pi",
        "history",
        "high",
        "Pi keeps recent tokens and uses its summary sections",
        ["pi.claim.keep-recent", "pi.gap.keep-recent", "pi.gap.summary-prompt"],
        {
            "keepRecentTokens": 20000,
            "sections": [
                "Goal",
                "Constraints & Preferences",
                "Progress",
                "Key Decisions",
                "Next Steps",
                "Critical Context",
            ],
            "update_uses_previous_summary": True,
            "split_turn_prefix": True,
        },
        [
            src("packages/coding-agent/src/core/compaction/compaction.ts", "120-130"),
            src("packages/coding-agent/src/core/compaction/compaction.ts", "509-579"),
        ],
        {"history": "synthetic long conversation"},
        pi_pre(),
        "Compare retained recent region and summary section headings. Exact prompt sentences are TODO-023.",
        "print",
    ),
    case(
        "pi.request.thinking-medium",
        "pi",
        "request",
        "high",
        "Pi default thinking level",
        ["pi.gap.thinking-medium"],
        {"thinking": "medium_where_supported", "fallback_recorded": True},
        [src("packages/coding-agent/src/core/defaults.ts", "3")],
        {"model_without_medium": "nearest supported level"},
        pi_pre(),
        "Compare the effective thinking field and any capability fallback reason.",
        "print",
    ),
    case(
        "pi.session.print-continue",
        "pi",
        "session",
        "medium",
        "Pi print mode then continuation",
        ["pi.gap.sessions"],
        {
            "print_exits_after_prompt": True,
            "continue_flag": "-c",
            "resume_flag": "-r",
            "next_request_rebuilds_from_session": True,
        },
        [
            src("packages/coding-agent/src/cli/args.ts", "155-157"),
            src("packages/coding-agent/src/cli/args.ts", "221"),
        ],
        {"first": "pi -p <task>", "second": "pi -c -p <continuation>"},
        pi_pre(),
        "A continued session must build the same next request under the same model and environment. JSONL bytes are out of interchange scope.",
        "print",
    ),
    case(
        "pi.request.tokens-and-cache",
        "pi",
        "request",
        "low",
        "Pi max tokens and prompt cache defaults",
        ["pi.gap.max-tokens", "pi.gap.prompt-cache", "pi.gap.section-updates"],
        {
            "max_tokens": "model maximum clamped to remaining context",
            "cache": "short retention marks",
            "section_updates": "later prompt diffs may be sent mid-conversation",
        },
        [
            src("packages/ai/src/api/anthropic-messages.ts", "1125-1135"),
            src("packages/ai/src/api/anthropic-messages.ts", "1381-1397"),
            src("packages/coding-agent/src/core/system-prompt.ts", "237-249"),
        ],
        {"protocol": "anthropic-messages"},
        pi_pre(),
        "Compare effective fields. Equivalent host cache behavior is recorded, not rewritten.",
        "print",
        comparison_status="provider_equivalent_or_later_scope",
    ),
    case(
        "pi.tools.optional",
        "pi",
        "tools",
        "low",
        "Pi optional grep find and ls tools",
        ["pi.gap.optional-tools"],
        {
            "default_absent": True,
            "when_enabled": ["grep", "find", "ls"],
            "bash_fallback_rule_absent_when_present": True,
        },
        [
            src("packages/coding-agent/src/core/tools/index.ts", "173-180"),
            src("packages/coding-agent/src/core/system-prompt.ts", "121-128"),
        ],
        {"tools_flag": "read,grep,find,ls"},
        pi_pre(),
        "Default print-mode cases keep these tools off. This case records the optional invocation only.",
        "print",
        comparison_status="non_default_invocation",
    ),
]


def finding_map() -> list[dict]:
    mapped: dict[str, dict] = {}
    for item in CASES:
        for fid in item["finding_ids"]:
            row = mapped.setdefault(
                fid, {"finding_id": fid, "case_ids": [], "scope_decision": None}
            )
            row["case_ids"].append(item["id"])
    for decision in SCOPE:
        for fid in decision["applies_to"]:
            row = mapped.setdefault(
                fid, {"finding_id": fid, "case_ids": [], "scope_decision": None}
            )
            row["scope_decision"] = decision["id"]
    missing = [item["id"] for item in FINDINGS if item["id"] not in mapped]
    if missing:
        raise SystemExit(f"unmapped findings: {missing}")
    return [mapped[item["id"]] for item in FINDINGS]


TREE_FILES = {
    "default": {
        "workspace/README.txt": "synthetic workspace\n",
        "home/.keep": "",
    },
    "fh-open": {
        "workspace/AGENTS.md": "Prefer small synthetic examples.\n",
        "workspace/pkg/CLAUDE.md": "Keep package notes short.\n",
        "home/AGENTS.md": "Use invented names only.\n",
        "home/skills/synthetic-review/SKILL.md": "---\nname: synthetic-review\ndescription: Review a synthetic note.\n---\nRead the note, then reply.\n",
        "workspace/.agents/skills/hidden-skill/SKILL.md": "---\nname: hidden-skill\ndescription: Hidden from the model.\ndisable-model-invocation: true\n---\nDo not list this skill.\n",
    },
    "pi-open": {
        "home/.pi/agent/AGENTS.md": "Agent-dir guidance for synthetic runs.\n",
        "workspace/AGENTS.md": "Workspace guidance.\n",
        "workspace/pkg/CLAUDE.md": "Package guidance.\n",
        "home/.pi/agent/skills/synthetic-review/SKILL.md": "---\nname: synthetic-review\ndescription: Review a synthetic note.\n---\nRead the note, then reply.\n",
        "workspace/.pi/skills/local-skill/SKILL.md": "---\nname: local-skill\ndescription: Local synthetic skill.\n---\nStay local.\n",
    },
    "edit": {
        "workspace/notes.txt": "alpha\nbeta\ngamma\n",
        "workspace/crlf-bom.txt": "\ufeffalpha\r\nbeta\r\ngamma\r\n",
        "workspace/fuzzy.txt": FUZZY_TEXT,
    },
    "read": {
        "workspace/empty.txt": "",
        "workspace/long.txt": "\n".join(f"line-{i:04d}" for i in range(1, 2101)) + "\n",
        "workspace/wide-line.txt": ("W" * 60000) + "\n",
        "workspace/pixel.png": PNG_BYTES,
    },
    "history": {
        "workspace/conversation.txt": CONVERSATION_TEXT,
    },
}


def write_tree(fixture_id: str, kind: str) -> str:
    tree = FIXTURES / fixture_id / "tree"
    if tree.exists():
        for path in sorted(tree.rglob("*"), reverse=True):
            if path.is_file():
                path.unlink()
            elif path.is_dir():
                path.rmdir()
    files = {}
    files.update(TREE_FILES["default"])
    files.update(TREE_FILES.get(kind, {}))
    if fixture_id == "fh.opening.instruction-truncation":
        files["workspace/AGENTS.md"] = "A" * 40000 + "END-MARKER"
    elif fixture_id == "pi.prompt.system-overrides":
        files["workspace/.pi/SYSTEM.md"] = "Synthetic replacement prompt.\n"
        files["workspace/.pi/APPEND_SYSTEM.md"] = "Synthetic addendum.\n"
    elif fixture_id == "pi.tools.parallel":
        files.update({"workspace/a.txt": "alpha\n", "workspace/b.txt": "beta\n"})
    elif fixture_id == "fh.history.image-rejection":
        files["workspace/pixel.png"] = PNG_BYTES
    elif fixture_id == "pi.history.summary-shape":
        files["workspace/previous-summary.md"] = PREVIOUS_SUMMARY
    elif fixture_id in {
        "fh.history.fallback-compaction",
        "fh.history.overflow-retry",
        "pi.history.compaction-before-call",
        "pi.recovery.overflow-once",
        "pi.history.summary-shape",
    }:
        files["workspace/conversation.txt"] = CONVERSATION_TEXT
    for rel, content in files.items():
        path = tree / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(
            content if isinstance(content, bytes) else content.encode("utf-8")
        )
    return tree_digest(tree)


def fixture_kind(case_item: dict) -> str:
    family = case_item["family"]
    if case_item["id"] in {
        "fh.opening.user-and-project",
        "fh.opening.skills",
        "fh.opening.untrusted",
        "fh.opening.cwd-named",
        "fh.opening.first-user-once",
        "fh.opening.instruction-truncation",
    }:
        return "fh-open"
    if case_item["id"] in {
        "pi.prompt.guidance",
        "pi.prompt.skills",
        "pi.prompt.layout",
        "pi.prompt.cwd",
        "pi.prompt.system-overrides",
    }:
        return "pi-open"
    if family == "edit":
        return "edit"
    if family == "read":
        return "read"
    if case_item["id"] in {
        "fh.history.fallback-compaction",
        "fh.history.overflow-retry",
        "pi.history.compaction-before-call",
        "pi.recovery.overflow-once",
        "pi.history.summary-shape",
    }:
        return "history"
    return "default"


def synthetic_replies(item: dict) -> list[dict]:
    example = item["example"]
    cid = item["id"]
    terminal = {"type": "message", "text": "Synthetic completion."}
    if item["family"] in {"opening", "prompt"} and cid != "fh.opening.first-user-once":
        return [terminal]
    if cid in {
        "fh.bash.schema",
        "fh.request.defaults",
        "fh.host.api-key-routing",
        "pi.tools.default-order",
        "pi.request.thinking-medium",
        "pi.session.print-continue",
        "pi.tools.optional",
    }:
        return [terminal]
    if cid == "pi.edit.edits-array":
        name, arguments = "edit", example["call"]
    elif cid == "pi.edit.atomic-and-fuzzy":
        name, arguments = (
            "edit",
            {
                "path": "crlf-bom.txt",
                "edits": [{"oldText": "beta", "newText": "BETA"}],
            },
        )
    elif cid == "pi.read.head-continuation":
        name, arguments = "read", example
    elif cid == "pi.read.errors-images-empty":
        name, arguments = "read", {"path": "pixel.png"}
    elif cid == "pi.paths.and-write":
        name, arguments = "write", example["write"]
    elif cid in {"fh.opening.first-user-once", "fh.history.status-line"}:
        name, arguments = (
            "bash",
            {"command": "printf ready", "description": "Print ready"},
        )
    elif cid == "fh.history.transcript-write":
        name, arguments = (
            "bash",
            {
                "command": "printf start; sleep 1; printf mid",
                "description": "Print a marker around a short wait",
            },
        )
    elif cid == "pi.bash.render":
        name, arguments = "bash", {"command": "printf ok"}
    elif item["family"] == "bash" or cid == "fh.permissions.no-approvals":
        name = "bash"
        arguments = next(
            (
                example[key]
                for key in (
                    "without_description",
                    "valid_call",
                    "omitted_timeout_call",
                    "empty",
                )
                if isinstance(example.get(key), dict)
            ),
            example,
        )
        if "command" not in arguments:
            return []
    else:
        return []
    return [{"type": "function_call", "name": name, "arguments": arguments}, terminal]


def run_record(case_item: dict, digest: str) -> dict:
    style = case_item["style"]
    pre = case_item["preconditions"]
    if style == "freehand":
        invocation = FH_HEADLESS
        settings = {
            "reasoning_effort": "high",
            "max_turns": 1000,
            "bash_timeout_s": 120,
            "parallel_tool_calls": True,
            "compaction_enabled": False,
            "tools": ["bash"],
        }
        sha = FREEHAND_SHA
    else:
        invocation = PI_PRINT
        settings = {
            "thinking": "medium",
            "bash_timeout": None,
            "tool_execution": "parallel",
            "compaction_enabled": True,
            "tools": ["read", "bash", "edit", "write"],
            "extensions": [],
        }
        sha = PI_SHA
    return {
        "case_id": case_item["id"],
        "style": style,
        "reference_sha": sha,
        "invocation": invocation,
        "model": pre["model"],
        "effective_settings": settings,
        "host_limits": {
            "network": "loopback-only-when-runtime-authorized",
            "credentials": "synthetic-none",
            "workspace_escape": "record host denial; do not widen",
        },
        "time": {"fixed_utc": pre["time"], "clock": "frozen"},
        "trust": pre["trust"],
        "cwd": pre["cwd"],
        "home": pre["home"],
        "reply_script": synthetic_replies(case_item),
        "initial_filesystem": {"root": "tree", "digest": digest},
        "restore": RESTORE,
        "expectation_kind": "source_derived",
        "runtime_evidence": "unmeasured",
        "driver": driver_record(case_item, settings, invocation, sha),
    }


def driver_record(case_item: dict, settings: dict, invocation: dict, sha: str) -> dict:
    pre = case_item["preconditions"]
    script = synthetic_replies(case_item)
    specialized = not script
    restore_steps = [
        "use an empty destination outside the source fixture",
        "copy tree/home and tree/workspace into the destination",
        "verify the published digest of restored bytes",
        "map the recorded cwd into the restored workspace",
        "map FREEHAND_HOME and the Pi agent directory onto the restored home",
    ]
    preconditions = [
        f"apply trust={pre['trust']} after restore",
        "apply the recorded model id, context window and capability flags",
        "freeze time at the recorded UTC instant",
        "keep host_limits loopback-only-when-runtime-authorized with synthetic-none credentials",
        "bind the declared protocol and invocation without starting an unpinned binary",
    ]
    if pre.get("git_repository"):
        preconditions.append(
            "initialize a disposable Git repository in the restored workspace before the agent starts"
        )
    if case_item["id"] in SPECIALIZED_LIMITS:
        preconditions.append(SPECIALIZED_LIMITS[case_item["id"]])
        preconditions.append(
            "the current loopback recorder cannot represent this exchange; keep the reply script empty"
        )
    if case_item["id"] == "pi.tools.optional":
        preconditions.append(
            "invoke pi -p with --tools read,grep,find,ls and extensions disabled"
        )
    if case_item["id"] == "pi.session.print-continue":
        preconditions.append(
            "after print mode exits, continue with pi -c -p against the same session"
        )
    if case_item["id"] == "fh.host.api-key-routing":
        preconditions.append(
            "point api_base at a foreign address and confirm the provider key is omitted"
        )
    observations = [
        "record the first serialized request",
        "record tool names, arguments and side effects when a call runs",
        "leave runtime_evidence unmeasured until a paired run exists",
    ]
    return {
        "kind": "specialized" if specialized else "synthetic_replay",
        "synthetic_client": not specialized,
        "protocol": pre["protocol"],
        "reference_sha": sha,
        "apply": {
            "trust": pre["trust"],
            "model": pre["model"],
            "time": {"fixed_utc": pre["time"], "clock": "frozen"},
            "host_limits": {
                "network": "loopback-only-when-runtime-authorized",
                "credentials": "synthetic-none",
                "workspace_escape": "record host denial; do not widen",
            },
            "cwd": pre["cwd"],
            "home": pre["home"],
            "effective_settings": settings,
            "invocation": invocation,
        },
        "restore_steps": restore_steps,
        "preconditions": preconditions,
        "observations": observations,
        "runtime_evidence": "unmeasured",
        "missing_evidence": "unmeasured",
    }


def publish() -> None:
    if FIXTURES.exists():
        for path in sorted(FIXTURES.rglob("*"), reverse=True):
            if path.is_file():
                path.unlink()
            elif path.is_dir():
                path.rmdir()
    dump(
        ROOT / "findings.json",
        {
            "schema_id": "harness-fidelity.findings.v1",
            "audits": {
                "freehand": "FreeHand headless source review at 67a968330f",
                "pi": "Pi print-mode source review at 7cf495dd7a",
            },
            "findings": FINDINGS,
        },
    )
    dump(
        ROOT / "scope.json",
        {"schema_id": "harness-fidelity.scope.v1", "decisions": SCOPE},
    )
    for item in CASES:
        item["preconditions"] = complete_preconditions(item)
    inventory = {
        "schema_id": "harness-fidelity.cases.v1",
        "inventory_version": "1.1.0",
        "pins": {
            "freehand": {"invocation": "headless -p", "sha": FREEHAND_SHA},
            "pi": {
                "invocation": "print mode, default coding tools, extensions disabled",
                "sha": PI_SHA,
            },
            "candidate_baseline": CANDIDATE_SHA,
        },
        "evidence_policy": {
            "expectations": "source_derived",
            "runtime_evidence": "unmeasured",
            "wording": "structural_only_until_TODO-023",
            "independent_of_candidate": True,
        },
        "finding_map": finding_map(),
        "cases": CASES,
    }
    dump(ROOT / "inventory.json", inventory)
    dump(
        ROOT / "openai-responses.json",
        {
            "comparison_version": "openai-responses/" + inventory["inventory_version"],
            "cases": [
                {
                    "case_id": item["id"],
                    "protocol": "openai-responses",
                    "style": item["style"],
                    "family": item["family"],
                    "critical": item["criticality"] == "critical",
                }
                for item in CASES
                if item["comparison_status"] == "in_scope"
            ],
        },
    )
    index = {"schema_id": "harness-fidelity.fixtures.v1", "fixtures": {}}
    for item in CASES:
        digest = write_tree(item["fixture_id"], fixture_kind(item))
        dump(
            FIXTURES / item["fixture_id"] / "digest.json",
            {"tree_sha256": digest, "algorithm": "sha256-relpath-nul-filehash"},
        )
        dump(FIXTURES / item["fixture_id"] / "run.json", run_record(item, digest))
        index["fixtures"][item["fixture_id"]] = {
            "case_id": item["id"],
            "digest": digest,
        }
    dump(FIXTURES / "index.json", index)


if __name__ == "__main__":
    publish()
