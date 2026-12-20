"""Build long turns from synthetic fixture text without prepopulating private journals."""

from pathlib import Path

HISTORY = {
    "fh.history.fallback-compaction",
    "fh.history.overflow-retry",
    "pi.history.compaction-before-call",
    "pi.history.summary-shape",
    "pi.recovery.overflow-once",
}
EMPTY_CUTOFF = [{"type": "empty"}, {"type": "cutoff", "text": "Partial answer."}]
OVERFLOW = {
    "type": "http_error",
    "code": "context_length_exceeded",
    "status": 400,
    "message": "The prompt is too long and exceeds the maximum context length.",
    "error_type": "invalid_request_error",
}


def long_turn(case, tree: Path):
    text = (tree / "workspace/conversation.txt").read_text()
    overflow = "overflow" in case
    replies = []
    # At 32k FreeHand counts the most recent output against its reserve.
    # The 200k Pi case crosses the threshold using recorded input usage.
    steps = 2 if case == "fh.history.fallback-compaction" else 3
    for step in range(steps):
        replies.append(
            {
                "type": "function_call",
                "name": "bash",
                "arguments": {
                    "command": "printf ok",
                    **({"description": "Print ok"} if case.startswith("fh.") else {}),
                },
                "prefix": f"Part {step + 1}\n" + text * 5,
                "input_tokens": 185000
                if step == 2 and not overflow
                else 12000 * step + 1000,
            }
        )
    if overflow:
        replies.append(OVERFLOW)
    replies.append({"type": "message", "text": "Synthetic summary."})
    return replies
