"""Emit the symbolic source projection as Lean definitions."""
import json

from project import caller_helper_projection, check_schema, codec_projection
from source import RECORD, name
from symbolic import Atom, Choice, Effect, Interpreter, Predicate, Sequence, Value

FIELDS = {"command_id": "commandId", "schedule_id": "scheduleId", "type": "typeName"}
VARIANTS = {"NoStream": "noStream", "StreamExists": "streamExists", "Any": "any", "At": "at"}


def expression(crate, value, aliases=()):
    for candidate, label in aliases:
        if value == candidate:
            return label
    if isinstance(value, (Atom, Sequence)):
        return value.code.replace(".type", ".typeName")
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, str):
        return json.dumps(value)
    if isinstance(value, Effect):
        if value.operation in {"serialize", "deserialize"}:
            return "(" + value.operation + " " + expression(crate, value.arguments[0], aliases) + ")"
        if value.operation == "restoreHeaders":
            return "(restoreHeaders " + expression(crate, value.arguments[0], aliases) + ")"
        if value.operation == "mapM":
            sequence, mapped = value.arguments
            return "(" + expression(crate, sequence, aliases) + ".mapM (fun e => " + expression(crate, mapped, aliases) + "))"
        raise ValueError("Unsupported Lean effect")
    if isinstance(value, Choice):
        if value.predicate.operation == "effect":
            effect, = value.predicate.arguments
            return "(match " + expression(crate, effect, aliases) + " with | .error _ => " + expression(crate, value.no, aliases) + " | .ok " + effect.binding + " => " + expression(crate, value.yes, aliases) + ")"
        return f"(if {expression(crate, value.predicate, aliases)} then {expression(crate, value.yes, aliases)} else {expression(crate, value.no, aliases)})"
    if isinstance(value, Predicate):
        if value.operation == "duplicates":
            return "(!uniqueHeaders " + expression(crate, value.arguments[0], aliases) + ")"
        if value.operation in {"empty", "emptyString"}:
            return f"({expression(crate, value.arguments[0], aliases)}.isEmpty)"
        if value.operation == "any":
            sequence, condition = value.arguments
            return f"({expression(crate, sequence, aliases)}.zipIdx.any (fun (e, index) => {expression(crate, condition, aliases)}))"
        left, right = value.arguments
        symbol = {"Eq": "=", "Ne": "≠", "Le": "≤", "Lt": "<", "Ge": "≥", "Gt": ">"}[value.operation]
        return f"(decide ({expression(crate, left, aliases)} {symbol} {expression(crate, right, aliases)}))"
    if isinstance(value, tuple) and value[0] == "map":
        _, sequence, projected = value
        if projected.adt != next(i for i, d in enumerate(crate.decls) if d and name(d) == RECORD + "::StoredEvent"):
            raise ValueError("Unexpected source collection mapper")
        if projected != codec_projection(crate)["encodeEventSource"]:
            raise ValueError("Encoded event mapper field flow differs from encodeEvent")
        return f"({expression(crate, sequence, aliases)}.map encodeEvent)"
    if isinstance(value, Value):
        if value.variant in {"Err", "Rejected", "InvalidRecord"}:
            return ".error .invalid" if value.variant == "Err" else ".invalid"
        if value.variant == "Ok":
            return f"(.ok {expression(crate, value.fields[0], aliases)})"
        if value.variant == "None":
            return "none"
        if value.variant == "Some":
            return f"(some {expression(crate, value.fields[0], aliases)})"
        if value.variant in VARIANTS:
            fields = " ".join(expression(crate, item, aliases) for item in value.fields)
            return "(." + VARIANTS[value.variant] + (" " + fields if fields else "") + ")"
        declaration = crate.decls[value.adt]
        if "Struct" in declaration["kind"]:
            fields = declaration["kind"]["Struct"]
            return "{ " + ", ".join(FIELDS.get(field["name"], field["name"]) + " := " + expression(crate, item, aliases)
                for field, item in zip(fields, value.fields, strict=True)) + " }"
    raise ValueError(f"Unsupported Lean source expression {value}")


def render_partial(crate):
    check_schema(crate)
    mapping = codec_projection(crate)
    encoded = mapping["encodeEvent"]
    lines = [HEADER, "def encodeEvent (e : Event) : StoredEvent :=", "  { " + ", ".join(
        FIELDS.get(field, field) + " := " + value.replace(".type", ".typeName") for field, value in encoded.items()) + " }", ""]
    interpreter = Interpreter(crate)
    constructor, = (f for f in crate.functions if f and name(f) == RECORD + "::new")
    guard, _ = interpreter.declaration("trogon_decider_runtime::stream::append_stream::StreamWritePrecondition")
    option, _ = interpreter.declaration("core::option::Option")
    lines += ["def newEntry (p : Prepared) (revision : Nat) (confirmed : Option Position) : Except Error Entry :=",
              "  match p.guard, confirmed with"]
    for variant in ["NoStream", "At", "Any", "StreamExists"]:
        source_guard = Value(guard, variant, (Atom("_guardPosition"),) if variant == "At" else ())
        prepared = interpreter.structure(RECORD + "::PreparedWakeup", {
            "command_id": Atom("p.commandId"), "schedule_id": Atom("p.scheduleId"),
            "guard": source_guard, "events": Atom("p.events"),
        })
        for present in [False, True]:
            receipt = Value(option, "Some", (Atom("_position"),)) if present else Value(option, "None")
            result = interpreter.explore(constructor, prepared, Atom("revision"), receipt)
            guard_pattern = "." + VARIANTS[variant] + (" _guardPosition" if variant == "At" else "")
            receipt_pattern = "some _position" if present else "none"
            lines.append("  | " + guard_pattern + ", " + receipt_pattern + " => " + expression(crate, result, [(prepared, "p"), (receipt, "confirmed")]))
    encoder, = (f for f in crate.functions if f and name(f) == RECORD + "::encode")
    lines += ["", "def toStored (renderSchedule : Id → String) (entry : Entry) : Except Error StoredWakeup :=",
              "  match entry.prepared.guard with"]
    for variant in ["NoStream", "At", "Any", "StreamExists"]:
        source_guard = Value(guard, variant, (Atom("position"),) if variant == "At" else ())
        header = Value(0, "Tuple", (Atom("h.1"), Atom("h.2")))
        event = interpreter.structure("trogon_decider_runtime::event::Event", {
            "id": Atom("e.id"), "type": Atom("e.type"), "content": Atom("e.content"),
            "headers": Sequence("e.headers", header),
        })
        prepared = interpreter.structure(RECORD + "::PreparedWakeup", {
            "command_id": Atom("entry.prepared.commandId"), "schedule_id": Atom("entry.prepared.scheduleId"),
            "guard": source_guard, "events": Sequence("entry.prepared.events", event),
        })
        entry = interpreter.structure(RECORD + "::WakeupJournalEntry", {
            "prepared": prepared, "revision": Atom("entry.revision"), "confirmed": Atom("entry.confirmed"),
        })
        result = interpreter.evaluate(encoder, entry)
        if result.variant == "Ok":
            serialized, = result.fields
            if serialized.variant != "Serialized":
                raise ValueError("Unexpected source serializer invocation")
            result = Value(result.adt, "Ok", serialized.fields)
        guard_pattern = "." + VARIANTS[variant] + (" position" if variant == "At" else "")
        lines.append("  | " + guard_pattern + " => " + expression(crate, result))
    from_request, = (f for f in crate.functions if f and name(f) == RECORD + "::from_request")
    lines += ["", "def fromRequest (deriveEvent : Id → Nat → Id) (commandId scheduleId : Id) (guard : Guard) (events : List Event) : Except Error Prepared :=",
              "  match guard with"]
    for variant in ["NoStream", "At", "Any", "StreamExists"]:
        source_guard = Value(guard, variant, (Atom("position"),) if variant == "At" else ())
        event = interpreter.structure("trogon_decider_runtime::event::Event", {
            "id": Atom("e.id"), "type": Atom("e.type"), "content": Atom("e.content"), "headers": Atom("e.headers"),
        })
        request = interpreter.structure("trogon_decider_runtime::stream::append_stream::AppendStreamRequest", {
            "stream_id": Atom("scheduleId"), "stream_write_precondition": source_guard,
            "events": Sequence("events", event),
        })
        result = interpreter.explore(from_request, Atom("commandId"), request)
        guard_pattern = "." + VARIANTS[variant] + (" position" if variant == "At" else "")
        lines.append("  | " + guard_pattern + " => " + expression(crate, result))
    lines += ["", "def uniqueHeaders (headers : HeaderEntries) : Bool := decide (headers.map Prod.fst).Nodup", "",
              "def decodeEvent (restoreHeaders : HeaderEntries → Except Error HeaderEntries) (e : StoredEvent) : Except Error Event :="]
    stored_event_id, _ = interpreter.declaration(RECORD + "::StoredEvent")
    decoder_functions = [f for f in crate.functions if f and name(f) == RECORD + "::decode::call_mut"]
    callback, = (f for f in decoder_functions if interpreter.ty(f["signature"]["inputs"][1]).get("Adt", {}).get("generics", {}).get("types")
                   and interpreter.ty(interpreter.ty(f["signature"]["inputs"][1])["Adt"]["generics"]["types"][0]).get("Adt", {}).get("id") == stored_event_id)
    callback_ty = interpreter.ty(interpreter.ty(callback["signature"]["inputs"][0])["Ref"][1])["Adt"]["id"]
    stored_event = interpreter.structure(RECORD + "::StoredEvent", {
        "id": Atom("e.id"), "type": Atom("e.type"), "content": Atom("e.content"),
        "headers": Sequence("e.headers", Value(0, "Tuple", (Atom("h.1"), Atom("h.2")))),
    })
    decoded = interpreter.explore(callback, Value(callback_ty, "decode"), Value(0, "Tuple", (stored_event,)))
    lines.append("  " + expression(crate, decoded))
    stored_guard, _ = interpreter.declaration(RECORD + "::ExactGuard")
    decoder, = (f for f in crate.functions if f and name(f) == RECORD + "::decode")
    lines += ["", "def fromStored (renderSchedule : Id → String) (deriveEvent : Id → Nat → Id)",
              "    (restoreHeaders : HeaderEntries → Except Error HeaderEntries) (record : StoredWakeup)",
              "    (revision : Nat) (expectedCommand expectedSchedule : Id) : Except Error Entry :=",
              "  match record.guard, record.confirmed with"]
    stored_cases = []
    for variant in ["NoStream", "At"]:
        for present in [False, True]:
            receipt = Value(option, "Some", (Atom("_position"),)) if present else Value(option, "None")
            record = interpreter.structure(RECORD + "::StoredWakeup", {
                "version": Atom("record.version"), "command_id": Atom("record.commandId"), "schedule_id": Atom("record.scheduleId"),
                "guard": Value(stored_guard, variant, (Atom("_guardPosition"),) if variant == "At" else ()),
                "events": Sequence("record.events", stored_event), "confirmed": receipt,
            })
            interpreter.contracts["serde_json::de::from_slice"] = lambda value: Value(-1, "Ok", (record,))
            result = interpreter.explore(decoder, Atom("_inputBytes"), Atom("revision"), Atom("expectedCommand"), Atom("expectedSchedule"))
            guard_pattern = "." + VARIANTS[variant] + (" _guardPosition" if variant == "At" else "")
            receipt_pattern = "some _position" if present else "none"
            lines.append("  | " + guard_pattern + ", " + receipt_pattern + " => " + expression(crate, result, [(decoded, "decodeEvent restoreHeaders e")]))
            stored_cases.append((record, result))
    byte_error = None
    byte_effect = None
    for record, expected in stored_cases:
        captured = []
        def deserialize(value):
            effect = Effect("deserialize", (value,), "record")
            captured.append(effect)
            return interpreter.effect(effect, record)
        interpreter.contracts["serde_json::de::from_slice"] = deserialize
        complete = interpreter.explore(decoder, Atom("bytes"), Atom("revision"), Atom("expectedCommand"), Atom("expectedSchedule"))
        if not isinstance(complete, Choice) or complete.predicate.operation != "effect":
            raise ValueError("Review source byte decoder result handling")
        effect, = complete.predicate.arguments
        if effect != Effect("deserialize", (Atom("bytes"),), "record") or complete.yes != expected:
            raise ValueError("Review source byte decoder input or continuation")
        if byte_error is not None and byte_error != complete.no:
            raise ValueError("Source deserialization error flow changed across variants")
        byte_error, byte_effect = complete.no, effect
    lines += ["", "def decodeBytes (deserialize : List UInt8 → Except Error StoredWakeup)",
              "    (renderSchedule : Id → String) (deriveEvent : Id → Nat → Id)",
              "    (restoreHeaders : HeaderEntries → Except Error HeaderEntries) (bytes : List UInt8)",
              "    (revision : Nat) (expectedCommand expectedSchedule : Id) : Except Error Entry :=",
              "  match " + expression(crate, byte_effect) + " with",
              "  | .error _ => " + expression(crate, byte_error),
              "  | .ok record => fromStored renderSchedule deriveEvent restoreHeaders record revision expectedCommand expectedSchedule"]
    lines += ["", "def encodeBytes (serialize : StoredWakeup → Except Error (List UInt8))",
              "    (renderSchedule : Id → String) (entry : Entry) : Except Error (List UInt8) :=",
              "  match entry.prepared.guard with"]
    def serialize(value):
        return interpreter.effect(Effect("serialize", (value,), "_bytes"), Atom("_bytes"))
    interpreter.contracts["serde_json::ser::to_vec"] = serialize
    event = interpreter.structure("trogon_decider_runtime::event::Event", {
        "id": Atom("e.id"), "type": Atom("e.type"), "content": Atom("e.content"),
        "headers": Sequence("e.headers", Value(0, "Tuple", (Atom("h.1"), Atom("h.2")))),
    })
    for variant in ["NoStream", "At", "Any", "StreamExists"]:
        source_guard = Value(guard, variant, (Atom("position"),) if variant == "At" else ())
        source_prepared = interpreter.structure(RECORD + "::PreparedWakeup", {
            "command_id": Atom("entry.prepared.commandId"), "schedule_id": Atom("entry.prepared.scheduleId"),
            "guard": source_guard, "events": Sequence("entry.prepared.events", event),
        })
        source_entry = interpreter.structure(RECORD + "::WakeupJournalEntry", {
            "prepared": source_prepared, "revision": Atom("entry.revision"), "confirmed": Atom("entry.confirmed"),
        })
        complete = interpreter.explore(encoder, source_entry)
        guard_pattern = "." + VARIANTS[variant] + (" position" if variant == "At" else "")
        lines.append("  | " + guard_pattern + " => " + expression(crate, complete))
    equality = caller_helper_projection(crate)
    lines += ["", "def sourcePreparedEq (left right : Prepared) : Bool :=", "  " + expression(crate, equality)]
    return "\n".join(lines) + "\n\nend JournalSource\n"


HEADER = """import Std

set_option linter.unusedVariables false

namespace JournalSource
abbrev Id := Nat
abbrev Position := Nat
abbrev Payload := List UInt8
abbrev HeaderEntries := List (String × String)
inductive Error where | invalid deriving DecidableEq
inductive Guard where | noStream | at (position : Position) | any | streamExists deriving DecidableEq
inductive StoredGuard where | noStream | at (position : Position) deriving DecidableEq
structure Event where
  id : Id
  typeName : String
  content : Payload
  headers : HeaderEntries
  deriving DecidableEq
structure Prepared where
  commandId : Id
  scheduleId : Id
  guard : Guard
  events : List Event
  deriving DecidableEq
structure Entry where
  prepared : Prepared
  revision : Nat
  confirmed : Option Position
  deriving DecidableEq
structure StoredEvent where
  id : Id
  typeName : String
  content : Payload
  headers : HeaderEntries
  deriving DecidableEq
structure StoredWakeup where
  version : Nat
  commandId : Id
  scheduleId : String
  guard : StoredGuard
  events : List StoredEvent
  confirmed : Option Position
  deriving DecidableEq
"""
