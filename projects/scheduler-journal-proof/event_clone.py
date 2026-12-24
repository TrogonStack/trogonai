"""Bind Vec<Event> clone identity to the actual compiler-derived Event Clone."""
from history import SOURCE_TYPES
from source import name
from symbolic import Atom, Interpreter

EVENT = "trogon_decider_runtime::event::Event"
CLONE = "trogon_decider_runtime::event::clone"
CONTRACTS = {
    "trogon_decider_runtime::event::event_id::clone": "EventId Clone preserves identifier representation",
    "trogon_decider_runtime::headers::header_map::clone": "Headers Clone preserves canonical header entries",
}


def validate_event_clone(crate):
    interpreter = Interpreter(crate)
    event_id, declaration = interpreter.declaration(EVENT)
    fields = declaration["kind"]["Struct"]
    if {field["name"]: interpreter.type_description(field["ty"]) for field in fields} != SOURCE_TYPES["Event"]:
        raise ValueError("Unsupported Event clone source schema")
    candidates = [function for function in crate.functions if function and name(function) == CLONE]
    if len(candidates) != 1:
        raise ValueError("Unsupported missing or ambiguous source Event Clone")
    function, = candidates
    if interpreter.ty(function["signature"]["output"]).get("Adt", {}).get("id") != event_id:
        raise ValueError("Unsupported source Event Clone output")
    event = interpreter.structure(EVENT, {field["name"]: Atom("event." + field["name"]) for field in fields})
    # These wrappers remain explicit library representation contracts.
    # The enclosing Event Clone body and all four source field flows are checked.
    for path in CONTRACTS:
        interpreter.contracts[path] = lambda value: value
    if interpreter.evaluate(function, event) != event:
        raise ValueError("Review source Event::clone field flow")


def event_clone_contracts(crate):
    validate_event_clone(crate)
    return dict(CONTRACTS)
