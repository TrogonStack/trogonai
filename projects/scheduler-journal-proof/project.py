"""Project the supported journal compiler output, rejecting unsupported changes."""
from itertools import product
import re

from source import RECORD, name
from symbolic import Atom, Interpreter, Predicate, Sequence, Value, show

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
    "StoredEvent": ["trogon_decider_codec::event_id::EventId", "alloc::string::String", "alloc::vec::Vec<u8>",
                    "alloc::vec::Vec<(alloc::string::String,alloc::string::String)>"],
}


def attributes(info, expected):
    if info["attributes"] != expected or info["rename"] is not None:
        raise ValueError("Review unsupported compiler source attribute")


def check_serde_implementations(crate, interpreter):
    """Permit only the supported Serde derives reported by the pinned compiler."""
    error = "Review unsupported journal Serde implementation"
    traits = {"Serialize": "serde_core::ser::Serialize", "Deserialize": "serde_core::de::Deserialize"}

    def require(condition):
        if not condition:
            raise ValueError(error)

    def source_span(meta):
        require(set(meta["span"]) == {"Untagged"})
        span = meta["span"]["Untagged"]
        require(span["generated_from_span"] is None)
        return span["data"]

    def source_boundary(meta):
        require(meta["is_local"] is True and meta["is_extern"] is False
                and meta["opacity"] == "Transparent" and meta["has_errors"] is False
                and meta["source_text"] is None)

    try:
        for short in ("StoredWakeup", "StoredEvent", "ExactGuard"):
            declaration_id, declaration = interpreter.declaration(RECORD + "::" + short)
            declaration_span = source_span(declaration["item_meta"])
            for label, path in traits.items():
                trait_ids = [i for i, trait in enumerate(crate.ir["trait_decls"]) if trait and name(trait) == path]
                require(len(trait_ids) == 1)
                trait_id, = trait_ids
                implementations = []
                for implementation in crate.ir["trait_impls"]:
                    if implementation and implementation["impl_trait"]["id"] == trait_id:
                        arguments = implementation["impl_trait"]["generics"]["types"]
                        require(bool(arguments))
                        if interpreter.ty(arguments[0]).get("Adt", {}).get("id") == declaration_id:
                            implementations.append(implementation)
                require(len(implementations) == 1)
                implementation, = implementations
                meta = implementation["item_meta"]
                source_boundary(meta)
                require(implementation["src"] == "Normal" and implementation["is_negative"] is False
                        and implementation["is_unsafe"] is False and not implementation["consts"]
                        and not implementation["types"])
                require(meta["attr_info"]["attributes"] == [{"Builtin": "AutomaticallyDerived"}]
                        and meta["attr_info"]["rename"] is None)
                span = source_span(meta)
                require(span["file_id"] == declaration_span["file_id"]
                        and span["beg"]["line"] == span["end"]["line"]
                        and span["beg"]["line"] < declaration_span["beg"]["line"])
                source_file, = [file for file in crate.ir["files"] if file["id"] == span["file_id"]]
                require(isinstance(source_file["contents"], str))
                lines = source_file["contents"].splitlines()
                line = lines[span["beg"]["line"] - 1]
                require(line.encode()[span["beg"]["col"]:span["end"]["col"]] == label.encode())
                derive = re.fullmatch(r"\s*#\[\s*derive\s*\(([^()]*)\)\s*\]\s*", line)
                require(derive is not None and label in [item.strip() for item in derive[1].split(",")])
                require(all(not between.strip() or re.fullmatch(r"\s*#\[.*\]\s*", between)
                            for between in lines[span["beg"]["line"]:declaration_span["beg"]["line"] - 1]))
                generics = implementation["generics"]
                require(all(not value for key, value in generics.items() if key != "regions")
                        and len(generics["regions"]) == (1 if label == "Deserialize" else 0))
                methods = implementation["methods"]
                require(len(methods) == (2 if label == "Deserialize" else 1)
                        and methods[0] is not None and all(method is None for method in methods[1:]))
                method = methods[0]
                require(method["kind"] == {"TraitMethod": [trait_id, 0]})
                function = crate.functions[method["skip_binder"]["id"]]
                source_boundary(function["item_meta"])
                require(function["item_meta"]["span"] == meta["span"]
                        and {"Impl": {"Trait": implementation["def_id"]}} in function["item_meta"]["name"]
                        and function["item_meta"]["name"][-1] == {"Ident": [label.lower(), 0]}
                        and isinstance(function["body"], dict) and "Structured" in function["body"])
    except (KeyError, IndexError, TypeError, AttributeError):
        raise ValueError(error) from None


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
    _, runtime_guard = interpreter.declaration(RUNTIME + "stream::append_stream::StreamWritePrecondition")
    runtime_variants = runtime_guard["kind"]["Enum"]
    if [(variant["name"], len(variant["fields"])) for variant in runtime_variants] != [
            ("Any", 0), ("StreamExists", 0), ("NoStream", 0), ("At", 1)]:
        raise ValueError("Review changed runtime guard variants")
    if [[interpreter.type_description(field["ty"]) for field in variant["fields"]] for variant in runtime_variants] != [
            [], [], [], [RUNTIME + "stream::stream_position::StreamPosition"]]:
        raise ValueError("Review changed runtime guard field type")
    def documented_attributes(info):
        attributes({**info, "attributes": [attribute for attribute in info["attributes"] if set(attribute) != {"DocComment"}]}, [])
    documented_attributes(runtime_guard["item_meta"]["attr_info"])
    for variant in runtime_variants:
        documented_attributes(variant["attr_info"])
        for field in variant["fields"]:
            documented_attributes(field["attr_info"])
    check_serde_implementations(crate, interpreter)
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
        "encodeEventSource": result,
        "newEntry": {"zeroRevision": zero.variant, "keepsPrepared": accepted.variant == "Ok" and accepted.fields[0].fields[0] == prepared},
        "encoderFields": {"version": dto_fields["version"], "confirmed": show(dto_fields["confirmed"])},
    }


def caller_helper_projection(crate):
    """Bind the caller's source helper and equality models to actual compiler bodies."""
    check_schema(crate)
    interpreter = Interpreter(crate)
    prepared = interpreter.structure(RECORD + "::PreparedWakeup", {
        "command_id": Atom("prepared.commandId"), "schedule_id": Atom("prepared.scheduleId"),
        "guard": Atom("prepared.guard"), "events": Atom("prepared.events"),
    })
    entry = interpreter.structure(RECORD + "::WakeupJournalEntry", {
        "prepared": prepared, "revision": Atom("entry.revision"), "confirmed": Atom("entry.confirmed"),
    })
    def invoke(method, argument):
        function, = (f for f in crate.functions if f and name(f) == RECORD + "::" + method)
        return interpreter.evaluate(function, argument)
    expected_request = interpreter.structure("trogon_decider_runtime::stream::append_stream::AppendStreamRequest", {
        "stream_id": Atom("prepared.scheduleId"), "stream_write_precondition": Atom("prepared.guard"),
        "events": Atom("prepared.events"),
    })
    for method, argument, expected in [
        ("prepared", entry, prepared), ("confirmed", entry, Atom("entry.confirmed")),
        ("command_id", prepared, Atom("prepared.commandId")), ("request", prepared, expected_request),
    ]:
        if invoke(method, argument) != expected:
            raise ValueError("Review source caller helper field flow: " + method)
    prepared_id, _ = interpreter.declaration(RECORD + "::PreparedWakeup")
    equality, = (f for f in crate.functions if f and name(f) == RECORD + "::eq"
                  and interpreter.ty(interpreter.ty(f["signature"]["inputs"][0])["Ref"][1])["Adt"]["id"] == prepared_id)
    left = interpreter.structure(RECORD + "::PreparedWakeup", {
        key: Atom("left." + value) for key, value in zip(SCHEMA["PreparedWakeup"], ["commandId", "scheduleId", "guard", "events"], strict=True)
    })
    right = interpreter.structure(RECORD + "::PreparedWakeup", {
        key: Atom("right." + value) for key, value in zip(SCHEMA["PreparedWakeup"], ["commandId", "scheduleId", "guard", "events"], strict=True)
    })
    for outcomes in product([False, True], repeat=4):
        interpreter.controls = {Predicate("Eq", (a, b)): truth for a, b, truth in zip(left.fields, right.fields, outcomes, strict=True)}
        if interpreter.evaluate(equality, left, right) != all(outcomes):
            raise ValueError("Review source PreparedWakeup equality field flow")
    interpreter.controls = {}
    return interpreter.explore(equality, left, right)


def validate_caller_accessors(crate):
    caller_helper_projection(crate)
