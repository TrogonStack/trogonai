"""How often could a harness have skipped the model and replayed a recorded step?

Reads trogonai-agent session logs (`events.jsonl`), turns each turn into the
steps the model chose, and asks: if we had kept a table of what came next
after a given state in earlier sessions, how often would that table have
named the step the model actually took?

A step is one model decision: the batch of tool calls one reply asked for,
or END when the reply finished the turn. The state before a step is the last
`--order` steps together with how their calls ended (status, exit code).

Sessions are replayed in time order and the table only learns from sessions
that started earlier, so a session never predicts itself.

Usage:
    python3 -I measure.py ~/.trogonai-agent/sessions [more dirs or files]
    python3 -I measure.py --json out.json --order 2 --min-support 3 DIR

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
END = ("END",)
TEXT = ("TEXT",)  # a reply that only spoke and let the turn go on
# A replay can only send tool calls. Ending a turn or replying in text is the model's.
NOT_REPLAYABLE = (END, TEXT)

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
    """One model decision: a batch of calls, END, or a marker."""

    calls: list[Call] = field(default_factory=list)
    marker: tuple | None = None

    def action(self, level: str) -> tuple:
        if self.marker is not None:
            return self.marker
        return tuple(sorted(c.signature(level) for c in self.calls))

    def outcome(self) -> tuple:
        if self.marker is not None:
            return ()
        return tuple(sorted(c.outcome for c in self.calls))

    def done(self, level: str) -> tuple:
        """What the step did, each call kept beside its own outcome."""
        if self.marker is not None:
            return self.marker
        return tuple(sorted(f"{c.signature(level)}={c.outcome}" for c in self.calls))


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
        if "exited" in process:
            code = (process["exited"] or {}).get("code")
            return f"{status}:exit0" if code == 0 else f"{status}:exit_nonzero"
        if "signaled" in process:
            return f"{status}:signaled"
    elif isinstance(process, str):
        return f"{status}:{process}"
    return status


def read_session(path: Path) -> Session:
    """Turns one events.jsonl into turns of steps."""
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
            event = frame.get("event")
            if not isinstance(event, dict) or len(event) != 1:
                skipped += 1  # read projections and frames this script does not know
                continue
            frames.append(frame)
    frames.sort(key=lambda f: f.get("seq", 0))

    turns: list[Turn] = []
    steps: list[Step] = []
    batch: Step | None = None
    by_id: dict[str, Call] = {}
    in_turn = False

    def close_batch():
        nonlocal batch
        if batch is not None and batch.calls:
            steps.append(batch)
        batch = None

    def close_turn(finished: bool):
        nonlocal steps, in_turn
        close_batch()
        if finished:
            # The reply that ended the turn is often written as a text-only step; it is END, once.
            if steps and steps[-1].marker == TEXT:
                steps.pop()
            steps.append(Step(marker=END))
        if steps:
            turns.append(Turn(steps=steps, finished=finished))
        steps = []
        by_id.clear()
        in_turn = False

    for frame in frames:
        (kind, payload), = frame["event"].items()
        payload = payload if isinstance(payload, dict) else {}
        if kind == "user":
            if in_turn:
                close_turn(finished=False)
            in_turn = True
        elif kind == "assistant":
            if payload.get("standalone_response"):
                close_batch()
                steps.append(Step(marker=TEXT))
        elif kind == "steering":
            close_batch()
            steps.append(Step(marker=STEERED))
        elif kind == "tool_call":
            if payload.get("provenance") == "provider_executed":
                continue  # the provider ran it; no harness step to skip
            in_turn = True
            if batch is None:
                batch = Step()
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
            close_turn(finished=True)
        elif kind == "interrupted":
            close_turn(finished=False)
    if in_turn or steps or batch:
        close_turn(finished=False)

    started = frames[0].get("timestamp_ms", 0) if frames else 0
    return Session(path=path, started_ms=started, turns=turns, skipped_lines=skipped)


def find_logs(inputs: list[str]) -> list[Path]:
    found: list[Path] = []
    for raw in inputs:
        path = Path(raw).expanduser()
        if path.is_file():
            found.append(path)
        elif path.is_dir():
            found.extend(sorted(path.rglob("events.jsonl")))
        else:
            print(f"warning: {path} does not exist", file=sys.stderr)
    return found


def contexts(turn: Turn, level: str, order: int):
    """Yields (state, action) for every step the model chose in a turn."""
    history: list[tuple] = [START] * order
    for step in turn.steps:
        if step.marker == STEERED:
            # A person spoke mid-turn: what came before no longer decides what comes next.
            history = [STEERED] * order
            continue
        state = tuple(history[-order:])
        yield state, step.action(level)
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
    table: dict[tuple, Counter] = defaultdict(Counter)
    score = Score()
    transitions: Counter = Counter()
    for session in sorted(sessions, key=lambda s: (s.started_ms, str(s.path))):
        learned: list[tuple] = []
        for turn in session.turns:
            for state, action in contexts(turn, level, order):
                learned.append((state, action))
                transitions[(state, action)] += 1
                score.steps += 1
                if action == END:
                    score.end_steps += 1
                seen = table.get(state)
                if not seen:
                    continue
                score.seen_state += 1
                if seen[action]:
                    score.repeat += 1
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
        # Learn after the whole session, so it never predicts its own later steps.
        for state, action in learned:
            table[state][action] += 1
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
repeat    : steps whose state and next step had both been seen in an earlier session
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
