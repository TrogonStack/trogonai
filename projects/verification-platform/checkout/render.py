"""Emit total finite functions only from validated typed data."""

from extract import COMMANDS, EVENTS, STATES, expect


def render(profile, table, trace):
    expect(
        tuple(profile["states"]) == STATES and tuple(profile["commands"]) == COMMANDS,
        "unsupported payment vocabulary",
    )
    edges = profile["transitions"]
    for s, c, e, t in edges:
        expect(
            s in STATES and c in COMMANDS and e in EVENTS and t in STATES,
            "foreign transition",
        )
    expect(all(e in EVENTS for e in trace), "unknown event in broker replay")
    lines = [
        "inductive Stage where | " + " | ".join(STATES) + " deriving DecidableEq",
        "inductive Command where | " + " | ".join(COMMANDS) + " deriving DecidableEq",
        "inductive Event where | " + " | ".join(EVENTS) + " deriving DecidableEq",
    ]

    def relation(name, domain, output, rows):
        lines.append(f"def {name} : Stage → {domain} → Option {output}")
        for s, x, y in rows:
            if y:
                lines.append(f"  | .{s}, .{x} => some .{y}")
        lines.append("  | _, _ => none")

    relation("decideRust", "Command", "Event", table["decide"])
    relation("evolveRust", "Event", "Stage", table["evolve"])
    relation("decideAtlas", "Command", "Event", [(s, c, e) for s, c, e, _ in edges])
    relation(
        "evolveAtlas",
        "Event",
        "Stage",
        list(dict.fromkeys((s, e, t) for s, _, e, t in edges)),
    )
    lines.append("def encode : Event → List Nat")
    for event, data in table["encode"]:
        lines.append(f"  | .{event} => {data}")
    lines.append("def decode : List Nat → Option Event")
    for byte, event in table["decode"]:
        lines.append(f"  | [{byte}] => some .{event}")
    lines.append("  | _ => none")
    lines.append(
        "def delivered : List Event := [" + ", ".join("." + e for e in trace) + "]"
    )
    return "\n".join(lines) + "\n"
