"""Emit the symbolic source projection as Lean definitions."""
import json

from project import check_schema, codec_projection
from source import RECORD, name
from symbolic import Atom, Choice, Interpreter, Predicate, Sequence, Value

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
    if isinstance(value, Choice):
        return f"(if {expression(crate, value.predicate, aliases)} then {expression(crate, value.yes, aliases)} else {expression(crate, value.no, aliases)})"
    if isinstance(value, Predicate):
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
    return "\n".join(lines) + "\n\nend JournalSource\n"


HEADER = """import Std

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
