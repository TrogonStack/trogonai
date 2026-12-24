"""Enumerate every command against a shortest history for each reachable state."""

import json
import re
from collections import deque
from pathlib import Path

HERE = Path(__file__).resolve().parent


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def unique(pairs):
    require(len(dict(pairs)) == len(pairs), "Duplicate field")
    return dict(pairs)


def load_profile(path=HERE / "checkout.json"):
    return json.loads(Path(path).read_bytes(), object_pairs_hook=unique)


def label(value):
    return (
        isinstance(value, str) and 0 < len(value) <= 1024 and value.strip() == value and value.isprintable()
    )


def slug(value):
    return re.sub(r"(?<!^)([A-Z])", r"-\1", value).lower()


def generate(profile):
    fields = {
        "namespace",
        "title",
        "stream",
        "description",
        "assumptions",
        "states",
        "commands",
        "transitions",
        "questions",
    }
    require(isinstance(profile, dict) and profile.keys() == fields, "Unexpected profile fields")
    for key in ("title", "description", "stream", "namespace"):
        require(label(profile[key]), f"Invalid {key}")
    for key in ("namespace", "stream"):
        require(re.fullmatch("[a-z][a-z0-9-]{0,39}", profile[key]), f"Invalid {key}")
    require(
        isinstance(profile["assumptions"], list)
        and 1 <= len(profile["assumptions"]) <= 32
        and all(map(label, profile["assumptions"])),
        "Expected scoped assumptions",
    )
    states, commands = profile["states"], profile["commands"]
    for values in (states, commands):
        require(
            isinstance(values, list)
            and 1 <= len(values) <= 16
            and all(label(v) and re.fullmatch("[A-Z][A-Za-z0-9]{0,31}", v) for v in values)
            and len(set(values)) == len(values),
            "Invalid or duplicate vocabulary",
        )
    require(
        isinstance(profile["transitions"], list)
        and len(profile["transitions"]) <= 128
        and all(isinstance(row, list) and len(row) == 4 for row in profile["transitions"]),
        "Expected up to 128 transition rows",
    )
    edges, evolution = {}, {}
    for source, command, event, target in profile["transitions"]:
        require(
            source in states
            and target in states
            and command in commands
            and label(event)
            and re.fullmatch("[A-Z][A-Za-z0-9]{0,31}", event),
            "Invalid transition",
        )
        require((source, command) not in edges, "Conflicting command outcomes")
        require(evolution.setdefault((source, event), target) == target, "Ambiguous event replay")
        edges[source, command] = event, target
    require({command for _, command in edges} == set(commands), "Command with no successful scenario")
    histories = {states[0]: []}
    queue = deque(histories)
    while queue:
        source = queue.popleft()
        for command in commands:
            if (source, command) in edges:
                event, target = edges[source, command]
                if target not in histories:
                    histories[target] = histories[source] + [event]
                    queue.append(target)
    require(histories.keys() == set(states), "Unreachable states")
    require(
        isinstance(profile["questions"], list)
        and len(profile["questions"]) <= 32
        and all(isinstance(row, list) and len(row) == 4 for row in profile["questions"]),
        "Expected up to 32 questions",
    )
    ids = set()
    for name, role, scope, question in profile["questions"]:
        require(
            label(name)
            and re.fullmatch("[a-z][a-z0-9-]{0,39}", name)
            and name not in ids
            and not name.startswith(("flag-", "opt-out-"))
            and role in ("domain", "administrator")
            and isinstance(scope, list)
            and scope
            and len(scope) == len(set(scope))
            and set(scope) <= set(commands)
            and label(question),
            "Invalid decision",
        )
        ids.add(name)
    require(ids, "Declare the unresolved policy questions")
    rows = []
    for source in states:
        for command in commands:
            event, target = edges.get((source, command), (None, source))
            rows.append(
                {
                    "id": f"{slug(source)}-{slug(command)}",
                    "given": histories[source],
                    "when": command,
                    "then": event,
                    "state": target,
                }
            )
    require(len({row["id"] for row in rows}) == len(rows), "Scenario identity collision")
    events = list(dict.fromkeys(event for event, _ in edges.values()))
    return {"states": states, "commands": commands, "events": events, "scenarios": rows}


if __name__ == "__main__":
    print(json.dumps(generate(load_profile()), indent=2))
