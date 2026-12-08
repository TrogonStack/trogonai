"""How often could a harness have skipped the model and replayed a recorded step?

Reads trogonai-agent session logs (`events.jsonl`), turns each turn into the
steps the model chose, and asks: if we had kept a table of what came next
after a given state in other sessions, how often would that table have named
the step the model actually took?

A step is one model call: the batch of tool calls one reply asked for, a reply
that only spoke and let the turn go on, or the reply that ended the turn. The
state before a step is the last `--order` steps, each call kept beside how it
ended (status, exit code).

Logs write a turn when it ends, so a step's own time is not known. A step is
scored as of the moment its turn started (`turn_summary.started_at_ms`, or the
end of the session's previous turn), and teaches other sessions only once its
turn was written. A session never predicts from itself, and a step only learns
from turns written strictly before its own turn started.

Two log formats are read: the conversation log (`{"event": {...}}` frames) and
the native event log (`{"kind": ..., "payload": ...}` frames, whose
`history_turn_committed` frames hold whole turns).

Usage:
    python3 measure.py ~/.trogonai-agent/sessions [more dirs or files]
    python3 measure.py --json out.json --order 2 --min-support 3 DIR

Tool arguments in session logs are verbatim and can hold secrets. This script
prints tool names and short argument digests only, unless --show-args.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from pathlib import Path

START = ("START",)
STEERED = ("STEERED",)
END = ("END",)  # the reply that ended the turn
TEXT = ("TEXT",)  # a reply that only spoke and let the turn go on
PROVIDER = ("PROVIDER",)  # a reply that asked the provider to run a tool itself
# A replay can only send tool calls the harness runs. Every other model call is the model's.
NOT_REPLAYABLE = (END, TEXT, PROVIDER)

# How precisely a call is compared. Only "exact" could actually be replayed,
# because a replay must send the arguments too. The other two show how much
# repetition there is in what the model does, before arguments are counted.
LEVELS = ("name", "shape", "exact")


@dataclass
class Call:
    call_id: str
    name: str
    arguments: str
    outcome: str = "pending"

    def signature(self, level: str) -> str:
        if level == "name":
            return self.name
        parsed = _parse_args(self.arguments)
        if level == "shape":
            keys = sorted(parsed) if isinstance(parsed, dict) else [type(parsed).__name__]
            return f"{self.name}({','.join(keys)})"
        canonical = json.dumps(parsed, sort_keys=True, separators=(",", ":"))
        return f"{self.name}#{hashlib.sha256(canonical.encode()).hexdigest()[:12]}"


@dataclass
class Step:
    """One model call: a batch of tool calls, or a marker."""

    ts: int = 0
    calls: list[Call] = field(default_factory=list)
    score_ts: float = float("-inf")  # when its turn started: what it may learn from
    learn_ts: float = float("inf")  # when its turn was written: when it may teach
    marker: tuple | None = None
    provider: bool = False  # the batch held a call the provider ran

    def action(self, level: str) -> tuple:
        if self.marker is not None:
            return self.marker
        # Calls keep the order the reply gave them: dispatch runs mutations in that order.
        return tuple(c.signature(level) for c in self.calls)

    def outcome(self) -> tuple:
        if self.marker is not None:
            return ()
        return tuple(c.outcome for c in self.calls)

    def done(self, level: str) -> tuple:
        """What the step did, each call kept beside its own outcome."""
        if self.marker == PROVIDER:
            return self.marker + tuple(f"{c.signature(level)}={c.outcome}" for c in self.calls)
        if self.marker is not None:
            return self.marker
        return tuple(f"{c.signature(level)}={c.outcome}" for c in self.calls)


@dataclass
class Turn:
    steps: list[Step]
    finished: bool  # turn_completed, not interrupted


@dataclass
class Session:
    path: Path
    started_ms: int
    turns: list[Turn]
    skipped_lines: int = 0


def _parse_args(raw: str):
    try:
        return json.loads(raw) if raw else {}
    except json.JSONDecodeError:
        return raw


def _outcome(result: dict) -> str:
    status = result.get("status") or "unknown"
    process = result.get("command_process_presentation")
    if isinstance(process, dict):
        if "exited" in process:  # conversation log
            return f"{status}:exit{(process['exited'] or {}).get('code')}"
        if "signaled" in process:
            return f"{status}:signal{(process['signaled'] or {}).get('signal')}"
        kind = process.get("kind")  # native event log
        if kind == "exit_code":
            return f"{status}:exit{process.get('value')}"
        if kind == "signal":
            return f"{status}:signal{process.get('value')}"
        if kind:
            return f"{status}:{kind}"
    elif isinstance(process, str):
        return f"{status}:{process}"
    return status


def _native_turn_events(turn: dict, ts: int) -> list[tuple[str, dict, int]]:
    """Writes one native `history_turn_committed` turn as conversation events."""
    kind = turn.get("kind")
    if kind not in ("assistant", "interrupted"):
        return []  # a compaction summary stands for turns already counted
    events: list[tuple[str, dict, int]] = [("user", {}, ts)]
    execution = turn.get("execution") or {}
    tool_steps = execution.get("tool_steps") or []
    steering = sorted(execution.get("steering") or [], key=lambda s: s.get("after_tool_step_count", 0))

    def steer_after(count: int):
        for item in steering:
            if item.get("after_tool_step_count", 0) == count:
                events.append(("steering", {"text": item.get("text", "")}, ts))

    steer_after(0)
    for index, step in enumerate(tool_steps):
        calls = step.get("tool_calls") or []
        if step.get("assistant") or not calls:
            events.append(("assistant", {"standalone_response": not calls}, ts))
        for call in calls:
            events.append(("tool_call", {
                "call_id": call.get("id"),
                "tool_name": call.get("name"),
                "arguments_json": call.get("arguments_json"),
                "provenance": "provider_executed" if call.get("provider_result") is not None else "trogonai_local",
            }, ts))
        for result in step.get("tool_results") or []:
            events.append(("tool_result", {**result, "call_id": result.get("tool_call_id")}, ts))
        steer_after(index + 1)
    summary = {"turn_summary": execution.get("turn_summary")}
    if kind == "assistant":
        if turn.get("assistant") or turn.get("provider_replay"):
            events.append(("assistant", {}, ts))
        events.append(("turn_completed", summary, ts))
    else:
        events.append(("interrupted", summary, ts))
    return events


def _events(path: Path) -> tuple[list[tuple[str, dict, int]], int, int]:
    """Reads either log format as (kind, payload, timestamp) events."""
    frames = []
    skipped = 0
    with path.open(encoding="utf-8", errors="replace") as handle:
        for line in handle:
            line = line.strip()
            if not line:
                continue
            try:
                frame = json.loads(line)
            except json.JSONDecodeError:
                skipped += 1  # a torn last line, most often
                continue
            if not isinstance(frame, dict):
                skipped += 1
                continue
            frames.append(frame)
    frames.sort(key=lambda f: f.get("seq", 0))

    events: list[tuple[str, dict, int]] = []
    for frame in frames:
        ts = frame.get("timestamp_ms", 0) or 0
        event = frame.get("event")
        if isinstance(event, dict) and len(event) == 1:
            (kind, payload), = event.items()
            events.append((kind, payload if isinstance(payload, dict) else {}, ts))
        elif frame.get("kind") == "history_turn_committed":
            payload = frame.get("payload") or {}
            events.extend(_native_turn_events(payload.get("turn") or {}, ts))
        elif "kind" in frame:
            pass  # other native frames say nothing about model calls
        else:
            skipped += 1  # read projections and frames this script does not know
    started = frames[0].get("timestamp_ms", 0) if frames else 0
    return events, skipped, started


def read_session(path: Path) -> Session:
    """Turns one events.jsonl into turns of steps."""
    events, skipped, started = _events(path)

    turns: list[Turn] = []
    steps: list[Step] = []
    batch: Step | None = None
    by_id: dict[str, Call] = {}
    in_turn = False
    final_reply_ts: int | None = None  # a reply after the last tool step, not yet followed by calls
    turn_first_ts: int | None = None
    previous_turn_end: float = float("-inf")  # unknown: a first turn with no start time learns nothing

    def close_batch():
        nonlocal batch
        if batch is not None and (batch.calls or batch.provider):
            if batch.provider:
                # A replay cannot ask the provider to run its own tool, so the whole reply is the model's.
                # Its local calls stay on the step: the next step's state still shows what they did.
                steps.append(Step(ts=batch.ts, calls=batch.calls, marker=PROVIDER))
            else:
                steps.append(batch)
        batch = None

    def close_turn(finished: bool, end_ts: int, payload: dict):
        nonlocal steps, in_turn, final_reply_ts, turn_first_ts, previous_turn_end
        close_batch()
        if finished:
            if steps and steps[-1].marker == TEXT:
                # The last text-only reply ended the turn; it is END, once.
                steps[-1].marker = END
            elif final_reply_ts is not None:
                steps.append(Step(ts=final_reply_ts, marker=END))
            # Otherwise the turn ended on a tool result with no reply after it
            # (an MCP input request, for one): no model call ended it.
        started = ((payload.get("turn_summary") or {}).get("started_at_ms") or 0) or previous_turn_end
        if turn_first_ts is not None:
            started = min(started, turn_first_ts)
        for step in steps:
            step.score_ts = started
            step.learn_ts = end_ts
        if steps:
            turns.append(Turn(steps=steps, finished=finished))
        previous_turn_end = end_ts
        steps = []
        by_id.clear()
        in_turn = False
        final_reply_ts = None
        turn_first_ts = None

    last_ts = 0
    for kind, payload, ts in events:
        if in_turn and turn_first_ts is None and kind not in ("turn_completed", "interrupted"):
            turn_first_ts = ts
        if kind == "user":
            if in_turn:
                close_turn(False, last_ts, {})
            in_turn = True
            turn_first_ts = ts
        elif kind == "assistant":
            close_batch()
            if payload.get("standalone_response"):
                steps.append(Step(ts=ts, marker=TEXT))
                final_reply_ts = None
            else:
                final_reply_ts = ts  # text before calls, or the final reply
        elif kind == "steering":
            close_batch()
            steps.append(Step(ts=ts, marker=STEERED))
            final_reply_ts = None
        elif kind == "tool_call":
            in_turn = True
            final_reply_ts = None
            if batch is None:
                batch = Step(ts=ts)
            if payload.get("provenance") == "provider_executed":
                batch.provider = True
                continue
            call = Call(
                call_id=str(payload.get("call_id", "")),
                name=str(payload.get("tool_name", "?")),
                arguments=str(payload.get("arguments_json", "")),
            )
            batch.calls.append(call)
            by_id[call.call_id] = call
        elif kind == "tool_result":
            call = by_id.get(str(payload.get("call_id", "")))
            if call is not None:
                call.outcome = _outcome(payload)
            close_batch()  # the next call belongs to the next reply
        elif kind == "turn_completed":
            close_turn(True, ts, payload)
        elif kind == "interrupted":
            close_turn(False, ts, payload)
        last_ts = ts
    if in_turn or steps or batch:
        close_turn(False, last_ts, {})

    return Session(path=path, started_ms=started, turns=turns, skipped_lines=skipped)


def find_logs(inputs: list[str]) -> list[Path]:
    found: list[Path] = []
    seen: set[Path] = set()
    for raw in inputs:
        path = Path(raw).expanduser()
        if path.is_file():
            candidates = [path]
        elif path.is_dir():
            candidates = sorted(path.rglob("events.jsonl"))
        else:
            print(f"warning: {path} does not exist", file=sys.stderr)
            continue
        for candidate in candidates:
            resolved = candidate.resolve()
            if resolved not in seen:  # a file named twice must not teach itself
                seen.add(resolved)
                found.append(candidate)
    return found


def contexts(turn: Turn, level: str, order: int):
    """Yields (step, state, action, after_steering) for every model call in a turn."""
    history: list[tuple] = [START] * order
    for step in turn.steps:
        if step.marker == STEERED:
            # A person spoke mid-turn: what came before no longer decides what comes next.
            history = [STEERED] * order
            continue
        state = tuple(history[-order:])
        yield step, state, step.action(level), state[-1] == STEERED
        history.append(step.done(level))


@dataclass
class Score:
    steps: int = 0
    seen_state: int = 0  # the state had been seen before at all
    repeat: int = 0  # the exact (state, action) had been seen before
    predicted: int = 0  # the table was confident enough to replay
    correct: int = 0
    wrong: int = 0
    end_steps: int = 0

    def as_dict(self) -> dict:
        d = self.__dict__.copy()
        d["coverage"] = _ratio(self.predicted, self.steps)
        d["precision"] = _ratio(self.correct, self.predicted)
        d["saved_share"] = _ratio(self.correct, self.steps)
        d["repeat_share"] = _ratio(self.repeat, self.steps)
        return d


def _ratio(a: int, b: int) -> float | None:
    return round(a / b, 4) if b else None


def measure(sessions: list[Session], level: str, order: int, min_support: int, confidence: float):
    """Scores every step against steps from other sessions' turns written before its turn started."""
    observations = []
    for index, session in enumerate(sessions):
        for turn in session.turns:
            for step, state, action, after_steering in contexts(turn, level, order):
                observations.append((step.score_ts, step.learn_ts, index, state, action, after_steering))
    to_score = sorted(observations, key=lambda o: o[0])
    to_learn = sorted(observations, key=lambda o: o[1])

    table: dict[tuple, Counter] = defaultdict(Counter)
    own: dict[int, dict[tuple, Counter]] = defaultdict(lambda: defaultdict(Counter))
    score = Score()
    transitions: Counter = Counter()
    learned = 0
    for score_ts, _, index, state, action, after_steering in to_score:
        # Only turns written strictly before this step's turn started may teach it.
        while learned < len(to_learn) and to_learn[learned][1] < score_ts:
            _, _, l_index, l_state, l_action, _ = to_learn[learned]
            table[l_state][l_action] += 1
            own[l_index][l_state][l_action] += 1
            learned += 1
        transitions[(state, action)] += 1
        score.steps += 1
        if action == END:
            score.end_steps += 1
        seen = table.get(state, Counter()) - own[index].get(state, Counter())
        if not seen:
            continue
        score.seen_state += 1
        if seen[action]:
            score.repeat += 1
        if after_steering:
            continue  # the first step after a person speaks is always the model's
        total = sum(seen.values())
        best, count = seen.most_common(1)[0]
        if best in NOT_REPLAYABLE:
            continue  # the model is asked; nothing is replayed
        if total >= min_support and count / total >= confidence:
            score.predicted += 1
            if best == action:
                score.correct += 1
            else:
                score.wrong += 1
    return score, transitions


def _describe(state: tuple, action: tuple) -> str:
    def fmt(a):
        return "+".join(a) if a else "-"

    before = " -> ".join(fmt(done) for done in state)
    return f"{before}  ==>  {fmt(action)}"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("paths", nargs="+", help="events.jsonl files or directories to search")
    parser.add_argument("--order", type=int, default=1, help="how many earlier steps make the state (default 1)")
    parser.add_argument("--min-support", type=int, default=2,
                        help="times a state must have been seen before replaying from it (default 2)")
    parser.add_argument("--confidence", type=float, default=0.9,
                        help="share of past visits the top next step must have (default 0.9)")
    parser.add_argument("--top", type=int, default=10, help="most repeated transitions to list (default 10)")
    parser.add_argument("--show-args", action="store_true",
                        help="print raw tool arguments in examples (they may hold secrets)")
    parser.add_argument("--json", metavar="FILE", help="also write the results as JSON")
    args = parser.parse_args(argv)
    if args.order < 1:
        parser.error("--order must be at least 1")

    logs = find_logs(args.paths)
    sessions = [read_session(p) for p in logs]
    sessions = [s for s in sessions if s.turns]
    skipped = sum(s.skipped_lines for s in sessions)
    turns = sum(len(s.turns) for s in sessions)
    print(f"{len(logs)} logs, {len(sessions)} sessions with turns, {turns} turns, {skipped} lines skipped")
    print(f"order={args.order} min_support={args.min_support} confidence={args.confidence}\n")
    if not sessions:
        print("nothing to measure")
        return 1

    results = {}
    exact_transitions: Counter = Counter()
    header = f"{'level':<6} {'steps':>7} {'repeat':>7} {'coverage':>9} {'precision':>10} {'saved':>7} {'wrong':>6}"
    print(header)
    print("-" * len(header))
    for level in LEVELS:
        score, transitions = measure(sessions, level, args.order, args.min_support, args.confidence)
        d = score.as_dict()
        results[level] = d

        def pct(v):
            return "   n/a" if v is None else f"{v * 100:5.1f}%"

        print(f"{level:<6} {score.steps:>7} {pct(d['repeat_share']):>7} {pct(d['coverage']):>9} "
              f"{pct(d['precision']):>10} {pct(d['saved_share']):>7} {score.wrong:>6}")
        if level == "exact":
            exact_transitions = transitions

    print("""
steps     : model calls (tool-call replies, text-only replies, final replies)
repeat    : steps whose state and next step had both been seen earlier in another session
coverage  : steps where the table was confident enough to replay
precision : of those replays, how many matched what the model did
saved     : model calls a replay would have skipped, as a share of all steps
wrong     : replays that would have sent the wrong step (the cost to weigh)
Only the 'exact' row is replayable; 'name' and 'shape' are upper bounds.""")

    print(f"\nMost repeated exact transitions (top {args.top}):")
    for (state, action), count in exact_transitions.most_common(args.top):
        if count < 2:
            break
        print(f"  {count:>5}x  {_describe(state, action)}")
    if args.show_args:
        _print_args(sessions, args.top)

    if args.json:
        Path(args.json).write_text(json.dumps({
            "logs": len(logs), "sessions": len(sessions), "turns": turns, "skipped_lines": skipped,
            "order": args.order, "min_support": args.min_support, "confidence": args.confidence,
            "levels": results,
        }, indent=2) + "\n")
    return 0


def _print_args(sessions: list[Session], top: int):
    digests: dict[str, str] = {}
    for session in sessions:
        for turn in session.turns:
            for step in turn.steps:
                for call in step.calls:
                    digests.setdefault(call.signature("exact"), call.arguments)
    print("\nArguments behind the digests (verbatim, may hold secrets):")
    for sig, raw in list(digests.items())[: top * 3]:
        print(f"  {sig}: {raw[:200]}")


if __name__ == "__main__":
    sys.exit(main())
