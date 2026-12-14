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
        left, right = value.arguments
        symbol = {"Eq": "=", "Ne": "≠", "Le": "≤", "Lt": "<", "Ge": "≥", "Gt": ">"}[value.operation]
        return f"(decide ({expression(crate, left, aliases)} {symbol} {expression(crate, right, aliases)}))"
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
