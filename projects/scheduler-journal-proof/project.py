"""Project the supported journal compiler output, rejecting unsupported changes."""
from source import RECORD, name
from symbolic import Atom, Interpreter, Sequence, Value, show

SCHEMA = {
    "PreparedWakeup": ["command_id", "schedule_id", "guard", "events"],
    "WakeupJournalEntry": ["prepared", "revision", "confirmed"],
    "StoredWakeup": ["version", "command_id", "schedule_id", "guard", "events", "confirmed"],
    "StoredEvent": ["id", "type", "content", "headers"],
}
RUNTIME = "trogon_decider_runtime::"
TYPES = {
    "PreparedWakeup": [RUNTIME + "command_id::CommandId", "trogon_scheduler_domain::commands::domain::schedule_id::ScheduleId",
                       RUNTIME + "stream::append_stream::StreamWritePrecondition", "alloc::vec::Vec<" + RUNTIME + "event::Event>"],
    "WakeupJournalEntry": [RECORD + "::PreparedWakeup", "u64", "core::option::Option<" + RUNTIME + "stream::stream_position::StreamPosition>"],
    "StoredWakeup": ["u8", RUNTIME + "command_id::CommandId", "alloc::string::String", RECORD + "::ExactGuard",
                     "alloc::vec::Vec<" + RECORD + "::StoredEvent>", "core::option::Option<" + RUNTIME + "stream::stream_position::StreamPosition>"],
    "StoredEvent": [RUNTIME + "event::event_id::EventId", "alloc::string::String", "alloc::vec::Vec<u8>",
                    "alloc::vec::Vec<(alloc::string::String,alloc::string::String)>"],
}


def attributes(info, expected):
    if info["attributes"] != expected or info["rename"] is not None:
        raise ValueError("Review unsupported compiler source attribute")


def check_schema(crate):
    result = {}
    interpreter = Interpreter(crate)
    for short, expected in SCHEMA.items():
        declaration, = (d for d in crate.decls if d and name(d) == RECORD + "::" + short)
        allowed = ([{"Unknown": {"path": "serde", "args": "deny_unknown_fields"}}]
                   if short in {"StoredWakeup", "StoredEvent"} else [])
        attributes(declaration["item_meta"]["attr_info"], allowed)
        fields = declaration["kind"]["Struct"]
        actual = [field["name"] for field in fields]
        if actual != expected:
            raise ValueError(f"Review changed source fields for {short}")
        if [interpreter.type_description(field["ty"]) for field in fields] != TYPES[short]:
            raise ValueError(f"Review changed source field type for {short}")
        for field in fields:
            attributes(field["attr_info"], [])
        result[short] = actual
    guard, = (d for d in crate.decls if d and name(d) == RECORD + "::ExactGuard")
    attributes(guard["item_meta"]["attr_info"], [])
    variants = guard["kind"]["Enum"]
    if [(v["name"], len(v["fields"])) for v in variants] != [("NoStream", 0), ("At", 1)]:
        raise ValueError("Review changed stored guard variants")
    expected_guard_types = [[], [RUNTIME + "stream::stream_position::StreamPosition"]]
    if [[interpreter.type_description(field["ty"]) for field in variant["fields"]] for variant in variants] != expected_guard_types:
        raise ValueError("Review changed stored guard field type")
    for variant in variants:
        attributes(variant["attr_info"], [])
        for field in variant["fields"]:
            attributes(field["attr_info"], [])
    return result


def codec_projection(crate):
    check_schema(crate)
    interpreter = Interpreter(crate)
    header = Value(0, "Tuple", (Atom("h.1"), Atom("h.2")))
    event = interpreter.structure("trogon_decider_runtime::event::Event", {
        "id": Atom("e.id"), "type": Atom("e.type"), "content": Atom("e.content"),
        "headers": Sequence("e.headers", header),
    })
    stored_event, _ = interpreter.declaration(RECORD + "::StoredEvent")
    candidates = [f for f in crate.functions if f and name(f) == RECORD + "::encode::call_mut"
                  and interpreter.ty(f["signature"]["output"]).get("Adt", {}).get("id") == stored_event]
    if len(candidates) != 1:
        raise ValueError("Expected original encoded-event mapper")
    function = candidates[0]
    closure_ty = interpreter.ty(interpreter.ty(function["signature"]["inputs"][0])["Ref"][1])["Adt"]["id"]
    result = interpreter.evaluate(function, Value(closure_ty, "encode"), Value(0, "Tuple", (event,)))
    fields = crate.decls[result.adt]["kind"]["Struct"]
    entry_constructor, = (f for f in crate.functions if f and name(f) == RECORD + "::new")
    guard, _ = interpreter.declaration("trogon_decider_runtime::stream::append_stream::StreamWritePrecondition")
    option, _ = interpreter.declaration("core::option::Option")
    prepared = interpreter.structure(RECORD + "::PreparedWakeup", {
        "command_id": Atom("p.commandId"), "schedule_id": Atom("p.scheduleId"),
        "guard": Value(guard, "NoStream"), "events": Atom("p.events"),
    })
    absent = Value(option, "None")
    zero = interpreter.evaluate(entry_constructor, prepared, 0, absent)
    accepted = interpreter.evaluate(entry_constructor, prepared, 7, absent)
    if zero.variant != "Err" or accepted.variant != "Ok":
        raise ValueError("Review journal constructor control flow")
    header = Value(0, "Tuple", (Atom("h.1"), Atom("h.2")))
    generic_event = interpreter.structure("trogon_decider_runtime::event::Event", {
        "id": Atom("e.id"), "type": Atom("e.type"), "content": Atom("e.content"),
        "headers": Sequence("e.headers", header),
    })
    encoding_prepared = interpreter.structure(RECORD + "::PreparedWakeup", {
        "command_id": Atom("entry.prepared.commandId"), "schedule_id": Atom("entry.prepared.scheduleId"),
        "guard": Value(guard, "NoStream"), "events": Sequence("entry.prepared.events", generic_event),
    })
    encoding_entry = interpreter.structure(RECORD + "::WakeupJournalEntry", {
        "prepared": encoding_prepared, "revision": Atom("entry.revision"), "confirmed": Atom("entry.confirmed"),
    })
    encoder, = (f for f in crate.functions if f and name(f) == RECORD + "::encode")
    encoded = interpreter.evaluate(encoder, encoding_entry)
    if encoded.variant != "Ok" or encoded.fields[0].variant != "Serialized":
        raise ValueError("Review source serializer invocation")
    dto = encoded.fields[0].fields[0]
    dto_fields = dict(zip([field["name"] for field in crate.decls[dto.adt]["kind"]["Struct"]], dto.fields, strict=True))
    return {
        "encodeEvent": {field["name"]: show(value) for field, value in zip(fields, result.fields, strict=True)},
        "newEntry": {"zeroRevision": zero.variant, "keepsPrepared": accepted.fields[0].fields[0] == prepared},
        "encoderFields": {"version": dto_fields["version"], "confirmed": show(dto_fields["confirmed"])},
    }
