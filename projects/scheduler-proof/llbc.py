"""Small evaluator for the straight-line and branching Charon LLBC in the scheduler.

This is part of the trusted translation. Only the listed library operations
have models. Unknown instructions, calls and projections fail extraction.
"""
import json
from dataclasses import dataclass


@dataclass(frozen=True)
class Value:
    tag: str
    fields: tuple = ()


def some(value):
    return Value("Some", (value,))


NONE = Value("None")
IDENTIFIER = object()


def name(item):
    return "::".join(x["Ident"][0] for x in item["item_meta"]["name"] if "Ident" in x)


def index(ref):
    return ref["Deduplicated"] if "Deduplicated" in ref else ref["Value"][0]


class Crate:
    def __init__(self, path, proto=None):
        self.proto = proto
        self.constants = {}
        self.types = {}

        def intern(obj):
            # Charon interns constants and types in separate index spaces.
            match obj:
                case {"Value": [i, [expr, _]]} if isinstance(i, int):
                    self.constants[i] = expr
                case {"Value": [i, {"Adt": adt}]} if isinstance(i, int):
                    self.types[i] = adt["id"]
            return obj

        raw = json.loads(path.read_text(), object_hook=intern)
        if raw["has_errors"]:
            raise ValueError("Charon reported errors")
        self.ir = raw["translated"]
        self.functions = self.ir["fun_decls"]
        self.decls = self.ir["type_decls"]

    def declaration(self, path):
        (decl,) = (item for item in self.decls if item and name(item) == path)
        return decl["kind"]

    def require_variants(self, path, expected):
        actual = {v["name"] for v in self.declaration(path)["Enum"]}
        if actual != expected:
            raise ValueError(f"Review changed variants of {path}: {actual ^ expected}")

    def type_name(self, ty):
        return name(self.decls[self.types[index(ty)]])

    def method(self, path, owner=None, source=None):
        def matches(fn):
            if owner is None:
                return "Impl" not in fn["item_meta"]["name"][-2]
            impl = fn["item_meta"]["name"][-2]["Impl"]["Trait"]
            args = self.ir["trait_impls"][impl]["impl_trait"]["generics"]
            return (self.type_name(args["types"][0]) == owner and
                    (source is None or self.type_name(args["types"][1]) == source))

        (item,) = (f for f in self.functions if f and "Ident" in f["item_meta"]["name"][-1] and name(f) == path and matches(f))
        return item

    def variant(self, adt, variant):
        decl = self.decls[adt["id"]]
        if variant is None:
            return name(decl).split("::")[-1]
        return decl["kind"]["Enum"][variant]["name"]

    def constant(self, ref, payload=None):
        match self.constants[index(ref)]:
            case {"TraitConst": [{"Value": [_, {"kind": {"Clause": {"Free": 0}},
                                               "trait_decl_ref": {"skip_binder": {"id": i}}}]}, slot]} if payload:
                trait = self.ir["trait_decls"][i]
                if name(trait) != "buffa::message::MessageName" or trait["consts"][slot]["name"] != "FULL_NAME":
                    raise ValueError("Expected MessageName::FULL_NAME")
                return self.evaluate(self.method(PROTO + "::FULL_NAME", payload))
            case {"Discriminant": [adt, variant]}:
                return self.variant(adt, variant)
            case {"Integer": sign}:
                return int(next(iter(sign.values()))[1])
            case {"Bool": v} | {"Str": v}:
                return v
            case {"Call": [{"kind": {"Fun": i}}, []]}:
                return self.evaluate(self.functions[i])
            case {"FnDef": {"kind": {"Fun": i}}}:
                return self.functions[i]
            case other:
                raise ValueError(f"Unsupported constant {other}")

    def call(self, target, args):
        f = self.functions[target["kind"]["Fun"]]
        match name(f), args:
            case ("core::option::as_ref" | "buffa::message_field::as_option" |
                  "buffa::enumeration::from" | "buffa_types::google::protobuf::clone" |
                  "buffa::message_field::clone" | "alloc::string::deref" |
                  "trogon_scheduler_domain::commands::domain::schedule_id::clone"), [v]:
                return v
            case "buffa::enumeration::as_known" | "buffa::message_field::some", [v]:
                return some(v)
            case "buffa::message_field::default", []:
                return NONE
            case "core::option::is_none", [Value(tag)]:
                return tag == "None"
            case "core::option::ok_or", [Value("Some", (v,)), _]:
                return Value("Ok", (v,))
            case "core::option::ok_or", [Value("None"), error]:
                return Value("Err", (error,))
            case "core::result::branch", [Value("Ok", fields)]:
                return Value("Continue", fields)
            case "core::option::map", [Value("Some", (v,)), mapper]:
                return some(self.evaluate(mapper, v))
            case "core::option::eq", [x, y] if all(v in (NONE, some(False), some(True)) for v in args):
                return x == y
            case "core::bool::then_some", [bool(enabled), value]:
                return some(value) if enabled else NONE
            case "trogon_decider_engine::decider_state::deref", [Value("Active" | "TerminalCheck", (state,))]:
                return state
            case "trogon_scheduler_domain::commands::domain::generated::eq", [Value(x, ()), Value(y, ())]:
                return x == y
            case ("trogon_scheduler_domain::commands::state::lifecycle" |
                  "trogon_scheduler_domain::commands::state::is_completed" |
                  "trogon_scheduler_domain::commands::proto_wire::generated::from_wire" |
                  "trogon_scheduler_domain::commands::proto_wire::generated::from"), [v]:
                return self.evaluate(f, v)
            case "alloc::string::to_string", [v] if v is IDENTIFIER:
                return Value("RenderedId")
            case "alloc::boxed::new", [v]:
                return v
            case "core::convert::into", [v]:
                source, dest = map(self.type_name, target["generics"]["types"])
                if (source, dest) == (PROTO.replace("::v1", "::state::v1::StateValue"), "buffa::enumeration::EnumValue"):
                    return v
                conversion = self.proto.method(PROTO + "::__buffa::oneof::schedule_event::from", dest, source)
                return self.proto.evaluate(conversion, v)
            case "trogon_decider_engine::decision::event", [event]:
                return Value("One", (event,))
            case "buffa::message::Message::encode_to_vec", [message]:
                ty = self.type_name(target["generics"]["types"][0])
                sink = []
                self.evaluate(self.method(PROTO + "::write_to", ty), message, object(), sink)
                return sink
            case "buffa::types::put_string_field", [field, text, sink]:
                sink.append((field, text))
                return Value("Unit")
            case "trogon_decider_codec::protobuf::event_type", []:
                ty = self.type_name(target["generics"]["types"][0])
                return self.evaluate(f, payload=ty)
            case other:
                raise ValueError(f"Unsupported LLBC call {other}")

    def evaluate(self, function, *args, payload=None):
        body = function["body"]["Structured"]
        if body["locals"]["arg_count"] != len(args):
            raise ValueError("Wrong argument count")
        slots = dict(enumerate(args, start=1))

        def place(p):
            match p["kind"]:
                case {"Local": i}:
                    return slots[i]
                case {"Global": {"id": i}}:
                    return self.constant(self.ir["global_decls"][i]["value"])
                case {"Projection": [base, "Deref"]}:
                    return place(base)
                case {"Projection": [base, {"Field": [_, i]}]}:
                    return place(base).fields[i]
                case other:
                    raise ValueError(f"Unsupported place {other}")

        def operand(arg):
            match arg:
                case {"Const": ref}:
                    return self.constant(ref, payload)
                case {"Move": p} | {"Copy": p}:
                    return place(p)
                case other:
                    raise ValueError(f"Unsupported operand {other}")

        def value(expr):
            match expr:
                case {"Use": [arg, _]}:
                    return operand(arg)
                case {"Ref": {"place": p}}:
                    return place(p)
                case {"Aggregate": [{"Adt": [adt, variant, None]}, fields]}:
                    return Value(self.variant(adt, variant), tuple(map(operand, fields)))
                case other:
                    raise ValueError(f"Unsupported assignment {other}")

        def assign(dest, v):
            match dest["kind"]:
                case {"Local": i}:
                    slots[i] = v
                case {"Projection": [{"kind": {"Local": i}}, {"Field": [_, field]}]}:
                    # evolve owns the state. Rebuild its value so earlier copies
                    # and the caller's input stay unchanged.
                    state = slots[i]
                    if state.tag != "State":
                        raise ValueError(f"Unexpected field write to {state.tag}")
                    fields = list(state.fields)
                    fields[field] = v
                    slots[i] = Value(state.tag, tuple(fields))
                case other:
                    raise ValueError(f"Unsupported assignment target {other}")

        def execute(block):
            for stmt in block["statements"]:
                match stmt["kind"]:
                    case {"Assign": [dest, expr]}:
                        assign(dest, value(expr))
                    case {"Call": {"call": call}}:
                        assign(call["dest"], self.call(
                            call["func"]["Regular"], list(map(operand, call["args"]))))
                    case {"Switch": {"data": data, "branches": branches}}:
                        match data["scrutinee"]:
                            case {"Discriminant": p}:
                                key = place(p).tag
                            case {"Value": arg}:
                                key = operand(arg)
                                if not isinstance(key, bool):
                                    raise ValueError("Expected a concrete boolean branch")
                            case other:
                                raise ValueError(f"Unsupported branch {other}")
                        cases = {self.constant(k): i for k, i in data["branches"]}
                        if execute(branches[cases.get(key, data["fallback"])]):
                            return True
                    case "Return":
                        return True
                    case {"StorageLive": _} | {"StorageDead": _} | {"Drop": _} | {"Borrowck": _}:
                        continue
                    case other:
                        raise ValueError(f"Unsupported statement {other}")
            return False

        if not execute(body["body"]):
            raise ValueError(f"No return in {name(function)}")
        return slots[0]


PROTO = "trogonai_scheduler_proto::gen::trogonai::scheduler::schedules::v1"
