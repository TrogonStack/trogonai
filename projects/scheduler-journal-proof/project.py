"""Project the supported journal compiler output, rejecting unsupported changes."""
from source import RECORD, name

SCHEMA = {
    "PreparedWakeup": ["command_id", "schedule_id", "guard", "events"],
    "WakeupJournalEntry": ["prepared", "revision", "confirmed"],
    "StoredWakeup": ["version", "command_id", "schedule_id", "guard", "events", "confirmed"],
    "StoredEvent": ["id", "type", "content", "headers"],
}


def attributes(info, expected):
    if info["attributes"] != expected or info["rename"] is not None:
        raise ValueError("Review unsupported compiler source attribute")


def check_schema(crate):
    result = {}
    for short, expected in SCHEMA.items():
        declaration, = (d for d in crate.decls if d and name(d) == RECORD + "::" + short)
        allowed = ([{"Unknown": {"path": "serde", "args": "deny_unknown_fields"}}]
                   if short in {"StoredWakeup", "StoredEvent"} else [])
        attributes(declaration["item_meta"]["attr_info"], allowed)
        fields = declaration["kind"]["Struct"]
        actual = [field["name"] for field in fields]
        if actual != expected:
            raise ValueError(f"Review changed source fields for {short}")
        for field in fields:
            attributes(field["attr_info"], [])
        result[short] = actual
    guard, = (d for d in crate.decls if d and name(d) == RECORD + "::ExactGuard")
    attributes(guard["item_meta"]["attr_info"], [])
    variants = guard["kind"]["Enum"]
    if [(v["name"], len(v["fields"])) for v in variants] != [("NoStream", 0), ("At", 1)]:
        raise ValueError("Review changed stored guard variants")
    for variant in variants:
        attributes(variant["attr_info"], [])
        for field in variant["fields"]:
            attributes(field["attr_info"], [])
    return result


def codec_projection(crate):
    return {}
