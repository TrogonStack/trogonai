"""Residualize the supported pure inspector LLBC over symbolic histories."""
from dataclasses import dataclass
import json

from source import index, name

INSPECT = "trogon_decider_runtime::stream::recover_append::inspect"
EVENT_EQ = "trogon_decider_runtime::event::eq"
RUNTIME = "trogon_decider_runtime::"
EVENT = RUNTIME + "event::Event"
POSITION = RUNTIME + "stream::stream_position::StreamPosition"
STRING = "alloc::string::String"

SOURCE_TYPES = {
    "AppendStreamRequest": {"stream_id": "&T0",
                            "stream_write_precondition": RUNTIME + "stream::append_stream::StreamWritePrecondition",
                            "events": "alloc::vec::Vec<" + EVENT + ">"},
    "ReadStreamResponse": {"current_position": "core::option::Option<" + POSITION + ">",
                           "events": "alloc::vec::Vec<" + RUNTIME + "event::stream_event::StreamEvent>"},
    "StreamEvent": {"stream_id": STRING, "event": EVENT, "stream_position": POSITION,
                    "recorded_at": "chrono::datetime::DateTime<chrono::offset::utc::Utc,chrono::offset::utc::Utc>"},
    "Event": {"id": RUNTIME + "event::event_id::EventId", "type": STRING,
              "content": "alloc::vec::Vec<u8>", "headers": RUNTIME + "headers::header_map::Headers"},
    "AppendStreamResponse": {"stream_position": POSITION},
}

FIELDS = {
    "AppendStreamRequest": {"stream_id": ("streamId", "Id"),
                            "stream_write_precondition": ("precondition", "Guard"),
                            "events": ("batch", ("List", "Event"))},
    "ReadStreamResponse": {"current_position": ("head", ("Option", "Nat")),
                           "events": ("events", ("List", "StreamEvent"))},
    "StreamEvent": {"stream_id": ("streamId", "String"), "event": ("event", "Event"),
                    "stream_position": ("position", "Nat"),
                    "recorded_at": ("recordedAt", "Timestamp")},
    "Event": {"id": ("id", "Nat"), "type": ("typeName", "String"),
              "content": ("content", "Payload"), "headers": ("headers", "HeaderEntries")},
    "AppendStreamResponse": {"stream_position": ("position", "Nat")},
}


@dataclass(frozen=True)
class Expr:
    op: str
    args: tuple = ()
    ty: object = None


@dataclass(frozen=True)
class Checked:
    value: Expr
    condition: Expr


@dataclass(frozen=True)
class Lookup:
    values: Expr
    offset: Expr
    element: object


def atom(label, ty):
    return Expr("atom", (label,), ty)


def literal(value):
    return Expr("literal", (value,), "Bool" if isinstance(value, bool) else "Nat")


def operation(op, *args, ty=None):
    return Expr(op, tuple(args), ty)


def failure(label):
    return Expr("constructor", ("Except", "Err", (Expr("string", (label,), "String"),)), "Outcome")


class Inspector:
    def __init__(self, crate):
        self.crate = crate
        self.serial = 0
        self.contracts = set()
        self.schemas = {}
        self.types = {}
        self.closures = {}
        self._collect_types(crate.ir)
        for short, expected in FIELDS.items():
            candidates = [decl for decl in crate.decls if decl
                          and name(decl).startswith("trogon_decider_runtime::")
                          and name(decl).split("::")[-1] == short]
            if len(candidates) != 1 or not isinstance(candidates[0]["kind"], dict):
                raise ValueError("Unsupported opaque inspector declaration " + short)
            fields = candidates[0]["kind"].get("Struct")
            if fields is None or set(field["name"] for field in fields) != set(expected):
                raise ValueError("Unsupported changed inspector fields " + short)
            if any(self.describe(field["ty"]) != SOURCE_TYPES[short][field["name"]] for field in fields):
                raise ValueError("Unsupported changed inspector field type " + short)
            self.schemas[short] = [field["name"] for field in fields]
        error = next(decl for decl in crate.decls if decl and
                     name(decl) == "trogon_decider_runtime::stream::recover_append::AppendRecoveryError")
        if not isinstance(error["kind"], dict) or "Enum" not in error["kind"]:
            raise ValueError("Unsupported opaque inspector error variants")
        for function in crate.functions:
            if not function or not name(function).startswith(INSPECT + "::"):
                continue
            parts = function["item_meta"]["name"]
            if len(parts) < 2 or "Impl" not in parts[-2]:
                continue
            impl = parts[-2]["Impl"].get("Trait")
            if impl is None:
                continue
            declaration = crate.ir["trait_impls"][impl]
            if "Closure" not in declaration["src"]:
                continue
            ty = declaration["impl_trait"]["generics"]["types"][0]
            adt = self._resolve_type(ty).get("Adt")
            if adt is None:
                raise ValueError("Unsupported closure self type")
            kind = name(function).split("::")[-1]
            if kind not in {"call_once", "call_mut", "call"}:
                raise ValueError("Unsupported closure call kind")
            self.closures[(adt["id"], kind)] = function
        target, = crate.ir["target_information"]
        self.usize_max = (1 << (target["value"]["target_pointer_size"] * 8)) - 1

    def _collect_types(self, obj):
        if isinstance(obj, dict):
            value = obj.get("Value")
            if isinstance(value, list) and len(value) == 2 and isinstance(value[1], dict):
                ty = value[1]
                if set(ty) & {"Adt", "Ref", "Scalar", "Var", "TypeVar", "RawPtr", "TraitType", "Arrow"}:
                    self.types[value[0]] = ty
            for value in obj.values():
                self._collect_types(value)
        elif isinstance(obj, list):
            for value in obj:
                self._collect_types(value)

    def _resolve_type(self, ty):
        if "Value" in ty:
            return ty["Value"][1]
        if "Deduplicated" in ty:
            return self.types[ty["Deduplicated"]]
        return ty

    def fresh(self, prefix):
        self.serial += 1
        return prefix + str(self.serial)

    def describe(self, reference):
        ty = self._resolve_type(reference)
        if "Ref" in ty:
            _, inner, mutability = ty["Ref"]
            return ("&" if mutability == "Shared" else "&mut ") + self.describe(inner)
        if "TypeVar" in ty:
            return "T" + str(ty["TypeVar"]["Free"])
        if "Scalar" in ty and ty["Scalar"] == {"Integer": {"Unsigned": "U8"}}:
            return "u8"
        if "Adt" in ty and ty["Adt"].get("builtin") is None:
            adt = ty["Adt"]
            label = name(self.crate.decls[adt["id"]])
            types = adt["generics"]["types"]
            return label + ("<" + ",".join(self.describe(value) for value in types) + ">" if types else "")
        raise ValueError("Unsupported inspector field type " + str(ty))

    def member(self, value, offset):
        if value.op in {"constructor", "closure", "record", "tuple"}:
            fields = value.args[-1]
            if offset >= len(fields):
                raise ValueError("Unsupported field projection")
            return fields[offset]
        if value.ty not in self.schemas:
            raise ValueError("Unsupported symbolic field receiver " + str(value.ty))
        source_field = self.schemas[value.ty][offset]
        target_field, ty = FIELDS[value.ty][source_field]
        return operation("field", value, target_field, ty=ty)

    def constant(self, ref):
        value = self.crate.constant(ref)
        if isinstance(value, (bool, int)):
            return literal(value)
        if isinstance(value, str):
            return Expr("string", (value,), "String")
        raise ValueError("Unsupported inspector constant")

    def constructor(self, adt, variant, fields):
        if adt.get("builtin") == "Tuple":
            return Expr("tuple", (tuple(fields),), ("Tuple", tuple(field.ty for field in fields)))
        identity = adt["id"]
        declaration = self.crate.decls[identity]
        full = name(declaration)
        short = full.split("::")[-1]
        if any(key[0] == identity for key in self.closures):
            return Expr("closure", (identity, tuple(fields)), ("Closure", identity))
        if short == "AppendStreamResponse":
            if len(fields) != 1 or fields[0].ty != "Nat":
                raise ValueError("Unsupported append response")
            return Expr("record", (short, tuple(fields)), short)
        if short == "RangeFrom":
            return Expr("range", tuple(fields), "Range")
        if short == "AppendRecoveryError":
            if not isinstance(declaration["kind"], dict):
                raise ValueError("Unsupported opaque error")
            label = declaration["kind"]["Enum"][variant]["name"]
            if fields:
                raise ValueError("Unsupported inspector error payload")
            return Expr("string", (label,), "String")
        if short in {"Option", "Result", "ControlFlow"}:
            label = declaration["kind"]["Enum"][variant]["name"]
            ty = "Outcome" if short == "Result" else short
            return Expr("constructor", ("Except" if short == "Result" else short,
                                       label, tuple(fields)), ty)
        raise ValueError("Unsupported inspector aggregate " + full)

    def closure(self, value, argument):
        identity = value.args[0]
        candidates = [self.closures.get((identity, kind)) for kind in ("call_once", "call_mut", "call")]
        function = next((candidate for candidate in candidates if candidate is not None), None)
        if function is None:
            raise ValueError("Unsupported inspector closure")
        return self.evaluate(function, [value, Expr("tuple", ((argument,),), ("Tuple", (argument.ty,)))])

    def mapper(self, value, ty, prefix="event"):
        variable = atom(self.fresh(prefix), ty)
        body = self.closure(value, variable)
        return Expr("lambda", (variable, body), ("Function", ty, body.ty))

    def call(self, target, args):
        if "Fun" not in target["kind"]:
            raise ValueError("Unsupported indirect inspector call")
        function = self.crate.functions[target["kind"]["Fun"]]
        full = name(function)
        if full.startswith(INSPECT + "::"):
            return self.evaluate(function, args)
        self.contracts.add(full)
        if full in {"trogon_decider_runtime::event::event_id::eq", "alloc::string::eq",
                    "alloc::vec::partial_eq::eq", "trogon_decider_runtime::headers::header_map::eq"}:
            if len(args) != 2 or args[0].ty != args[1].ty:
                raise ValueError("Unsupported envelope field equality")
            expected = {"trogon_decider_runtime::event::event_id::eq": "Nat",
                        "alloc::string::eq": "String", "alloc::vec::partial_eq::eq": "Payload",
                        "trogon_decider_runtime::headers::header_map::eq": "HeaderEntries"}[full]
            if args[0].ty != expected:
                raise ValueError("Unsupported envelope field equality type")
            return operation("equal", *args, ty="Bool")
        if full in {"alloc::vec::deref", "alloc::vec::as_slice", "core::slice::iter"}:
            return args[0]
        if full == "alloc::string::to_string" and args[0].op == "opaqueId":
            return atom("streamId", "String")
        if full == "core::slice::last":
            return operation("last", args[0], ty=("Option", args[0].ty[1]))
        if full == "core::option::map":
            value, closure = args
            mapper = self.mapper(closure, value.ty[1])
            return operation("optionMap", value, mapper, ty=("Option", mapper.args[1].ty))
        if full in {"core::cmp::PartialEq::ne", "core::cmp::PartialEq::eq"}:
            left, right = args
            if left.ty != right.ty or left.ty in {"Event", "StreamEvent"}:
                raise ValueError("Unsupported equality receiver")
            equal = operation("equal", left, right, ty="Bool")
            return operation("not", equal, ty="Bool") if full.endswith("::ne") else equal
        if full in {"core::cmp::PartialOrd::lt", "core::cmp::PartialOrd::le",
                    "core::cmp::PartialOrd::gt", "core::cmp::PartialOrd::ge"}:
            if any(value.ty != "Nat" for value in args):
                raise ValueError("Unsupported position comparison")
            return operation(full.split("::")[-1], *args, ty="Bool")
        if full == "core::slice::iter::any":
            values, closure = args
            mapper = self.mapper(closure, values.ty[1])
            return operation("any", values, mapper, ty="Bool")
        if full == "core::slice::windows":
            if args[1] != literal(2):
                raise ValueError("Unsupported slice window width")
            return operation("windows2", args[0], ty=("List", ("Window", args[0].ty[1])))
        if full == "core::iter::traits::iterator::Iterator::all":
            values, closure = args
            mapper = self.mapper(closure, values.ty[1], "pair")
            return operation("all", values, mapper, ty="Bool")
        if full == "core::slice::binary_search_by_key":
            values, key, closure = args
            mapper = self.mapper(closure, values.ty[1])
            if mapper.args[1].ty != "Nat" or key.ty != "Nat":
                raise ValueError("Unsupported binary search key")
            return operation("search", values, key, mapper, ty="SearchResult")
        if full == "core::result::map_err":
            value, closure = args
            mapper = self.mapper(closure, "Nat", "_searchError")
            return operation("mapError", value, mapper, ty="SearchResult")
        if full == "core::result::branch":
            return operation("branch", args[0], ty="ControlFlow")
        if full == "core::result::from_residual":
            if args[0].op != "constructor" or args[0].args[:2] != ("Except", "Err"):
                raise ValueError("Unsupported residual")
            return args[0]
        if full == "alloc::vec::index":
            values, span = args
            if span.op != "range":
                raise ValueError("Unsupported vector range")
            start, = span.args
            return Checked(operation("drop", values, start, ty=values.ty),
                           operation("le", start, operation("length", values, ty="Nat"), ty="Bool"))
        if full == "core::iter::traits::iterator::Iterator::filter":
            values, closure = args
            mapper = self.mapper(closure, values.ty[1])
            return operation("filter", values, mapper, ty=values.ty)
        if full == "std::collections::hash::set::contains":
            if args[0].ty != "Membership" or args[1].ty != "Nat":
                raise ValueError("Unsupported membership")
            return operation("member", *args, ty="Bool")
        if full in {"core::iter::adapters::filter::count", "alloc::vec::len"}:
            return operation("length", args[0], ty="Nat")
        if full == "core::slice::is_empty":
            return operation("empty", args[0], ty="Bool")
        if full == "core::iter::traits::iterator::Iterator::take":
            return operation("take", *args, ty=args[0].ty)
        if full == "core::iter::traits::iterator::Iterator::map":
            values, closure = args
            mapper = self.mapper(closure, values.ty[1])
            return operation("map", values, mapper, ty=("List", mapper.args[1].ty))
        if full == "core::iter::traits::iterator::Iterator::eq":
            if any(value.ty != ("List", "Event") for value in args):
                raise ValueError("Unsupported iterator equality")
            return operation("sequenceEq", *args, ty="Bool")
        if full == "core::slice::index::index":
            offset, values = args
            if isinstance(values.ty, tuple) and values.ty[0] == "Window":
                if offset not in {literal(0), literal(1)}:
                    raise ValueError("Unsupported window index")
                return operation("windowField", values, offset.args[0], ty=values.ty[1])
            if not isinstance(values.ty, tuple) or values.ty[0] != "List":
                raise ValueError("Unsupported slice index")
            return Lookup(values, offset, values.ty[1])
        raise ValueError("Unsupported inspector call " + full)

    def evaluate(self, function, arguments):
        if not isinstance(function.get("body"), dict) or "Structured" not in function["body"]:
            raise ValueError("Unsupported opaque inspector body")
        structured = function["body"]["Structured"]
        if structured["locals"]["arg_count"] != len(arguments):
            raise ValueError("Unsupported inspector argument count")
        slots = dict(enumerate(arguments, 1))

        def place(value, state):
            match value["kind"]:
                case {"Local": local}:
                    return state[local]
                case {"Projection": [base, "Deref"]}:
                    return place(base, state)
                case {"Projection": [base, {"Field": [_, offset]}]}:
                    return self.member(place(base, state), offset)
                case other:
                    raise ValueError("Unsupported inspector place " + str(other))

        def operand(value, state):
            if "Const" in value:
                return self.constant(value["Const"])
            if "Move" in value or "Copy" in value:
                return place(value.get("Move", value.get("Copy")), state)
            raise ValueError("Unsupported inspector operand")

        def usize_operand(value):
            if "Move" in value or "Copy" in value:
                place = value.get("Move", value.get("Copy"))
                return self._resolve_type(place["ty"]) == {"Scalar": {"Integer": {"Unsigned": "Usize"}}}
            if "Const" in value:
                constant = self.crate.constants[index(value["Const"])]
                unsigned = constant.get("Integer", {}).get("Unsigned")
                return isinstance(unsigned, list) and len(unsigned) == 2 and unsigned[0] == "Usize"
            return False

        def value(expression, state):
            if "Use" in expression:
                return operand(expression["Use"][0], state)
            if "Ref" in expression:
                return place(expression["Ref"]["place"], state)
            if "Aggregate" in expression:
                aggregate, fields = expression["Aggregate"]
                if "Adt" not in aggregate or aggregate["Adt"][2] is not None:
                    raise ValueError("Unsupported inspector aggregate kind")
                adt, variant, _ = aggregate["Adt"]
                return self.constructor(adt, variant, [operand(field, state) for field in fields])
            if "BinaryOp" in expression:
                kind, left, right = expression["BinaryOp"]
                left, right = operand(left, state), operand(right, state)
                if kind in ("Eq", "Ne"):
                    equal = operation("equal", left, right, ty="Bool")
                    return operation("not", equal, ty="Bool") if kind == "Ne" else equal
                if isinstance(kind, dict) and kind in ({"Sub": "Panic"}, {"Add": "Panic"}):
                    if not all(usize_operand(argument) for argument in expression["BinaryOp"][1:]):
                        raise ValueError("Unsupported non-usize inspector arithmetic")
                    op = "sub" if "Sub" in kind else "add"
                    result = operation(op, left, right, ty="Nat")
                    condition = (operation("le", right, left, ty="Bool") if op == "sub"
                                 else operation("le", result, literal(self.usize_max), ty="Bool"))
                    return Checked(result, condition)
                raise ValueError("Unsupported inspector binary operation " + str(kind))
            raise ValueError("Unsupported inspector assignment " + str(expression))

        def assign(destination, result, state, rest):
            if set(destination["kind"]) != {"Local"}:
                raise ValueError("Unsupported inspector destination")
            local = destination["kind"]["Local"]
            if isinstance(result, Checked):
                changed = dict(state)
                changed[local] = result.value
                return operation("if", result.condition, execute(rest, changed), failure("panic"), ty="Outcome")
            if isinstance(result, Lookup):
                variable = atom(self.fresh("indexed"), result.element)
                changed = dict(state)
                changed[local] = variable
                optional = operation("lookup", result.values, result.offset, ty=("Option", result.element))
                return operation("matchOption", optional, failure("panic"), variable,
                                 execute(rest, changed), ty="Outcome")
            changed = dict(state)
            changed[local] = result
            return execute(rest, changed)

        def execute(statements, state):
            if not statements:
                raise ValueError("Unsupported inspector fallthrough without return")
            statement, *rest = statements
            kind = statement["kind"]
            if kind == "Return":
                if 0 not in state:
                    raise ValueError("Unsupported inspector uninitialized return")
                return state[0]
            if isinstance(kind, dict):
                if any(key in kind for key in ("StorageLive", "StorageDead", "Drop", "Borrowck")):
                    return execute(rest, state)
                if "Assign" in kind:
                    destination, expression = kind["Assign"]
                    return assign(destination, value(expression, state), state, rest)
                if "Call" in kind:
                    call = kind["Call"]["call"]
                    if "Regular" not in call["func"]:
                        raise ValueError("Unsupported indirect inspector function")
                    result = self.call(call["func"]["Regular"],
                                       [operand(argument, state) for argument in call["args"]])
                    return assign(call["dest"], result, state, rest)
                if "Switch" in kind:
                    switch = kind["Switch"]
                    data = switch["data"]
                    branches = switch["branches"]
                    cases = {self.crate.constant(key): branch for key, branch in data["branches"]}
                    def branch(number, changed):
                        return execute(branches[number]["statements"] + rest, changed)
                    scrutinee = data["scrutinee"]
                    if "Value" in scrutinee:
                        condition = operand(scrutinee["Value"], state)
                        if condition.ty != "Bool":
                            raise ValueError("Unsupported nonboolean inspector branch")
                        yes = cases.get(True, data["fallback"])
                        no = cases.get(False, data["fallback"])
                        return operation("if", condition, branch(yes, dict(state)),
                                         branch(no, dict(state)), ty="Outcome")
                    if "Discriminant" in scrutinee:
                        target = scrutinee["Discriminant"]
                        current = place(target, state)
                        if set(target["kind"]) != {"Local"}:
                            raise ValueError("Unsupported symbolic match destination")
                        local = target["kind"]["Local"]
                        if current.op == "constructor":
                            tag = current.args[1]
                            return branch(cases.get(tag, data["fallback"]), dict(state))
                        if current.ty == ("Option", "Nat"):
                            binder = atom(self.fresh("guard"), "Nat")
                            no_state, yes_state = dict(state), dict(state)
                            no_state[local] = Expr("constructor", ("Option", "None", ()), "Option")
                            yes_state[local] = Expr("constructor", ("Option", "Some", (binder,)), "Option")
                            return operation("matchOption", current,
                                             branch(cases["None"], no_state), binder,
                                             branch(cases["Some"], yes_state), ty="Outcome")
                        if current.op == "branch":
                            binder = atom(self.fresh("found"), "Nat")
                            error = atom(self.fresh("searchFailure"), "String")
                            good, bad = dict(state), dict(state)
                            good[local] = Expr("constructor", ("ControlFlow", "Continue", (binder,)), "ControlFlow")
                            residual = Expr("constructor", ("Except", "Err", (error,)), "Outcome")
                            bad[local] = Expr("constructor", ("ControlFlow", "Break", (residual,)), "ControlFlow")
                            return operation("matchResult", current.args[0], binder,
                                             branch(cases["Continue"], good), error,
                                             branch(cases["Break"], bad), ty="Outcome")
                        raise ValueError("Unsupported symbolic inspector discriminant")
            raise ValueError("Unsupported inspector statement " + str(kind))

        return execute(structured["body"]["statements"], slots)

    def project(self):
        function, = [function for function in self.crate.functions
                     if function and name(function) == INSPECT]
        def record(short):
            fields = []
            for field in self.schemas[short]:
                target, ty = FIELDS[short][field]
                fields.append(Expr("opaqueId", ("streamId",), "Id")
                              if short == "AppendStreamRequest" and field == "stream_id"
                              else atom(target, ty))
            return Expr("record", (short, tuple(fields)), short)
        original = record("AppendStreamRequest")
        history = record("ReadStreamResponse")
        return self.evaluate(function, [original, atom("ids", "Membership"),
                                       atom("guard", ("Option", "Nat")), history])


def inspect_projection(crate):
    return Inspector(crate).project()


def inspection_contracts(crate):
    inspector = Inspector(crate)
    inspector.project()
    function, = [function for function in crate.functions if function and name(function) == EVENT_EQ]
    inspector.evaluate(function, [atom("left", "Event"), atom("right", "Event")])
    return sorted(inspector.contracts)


def lean(expression):
    op, args = expression.op, expression.args
    if op == "atom":
        return args[0]
    if op == "literal":
        return str(args[0]).lower() if isinstance(args[0], bool) else str(args[0])
    if op == "string":
        return json.dumps(args[0])
    if op == "field":
        return "(" + lean(args[0]) + ")." + args[1]
    if op == "constructor":
        family, tag, fields = args
        if family == "Option":
            return "none" if tag == "None" else "(some " + lean(fields[0]) + ")"
        if family == "Except":
            return "(.ok " + lean(fields[0]) + ")" if tag == "Ok" else "(.error " + lean(fields[0]) + ")"
        raise ValueError("Unsupported emitted constructor")
    if op == "record" and args[0] == "AppendStreamResponse":
        return lean(args[1][0])
    if op in {"equal", "add", "sub", "lt", "le", "gt", "ge"}:
        symbols = {"equal": "==", "add": "+", "sub": "-", "lt": "<", "le": "≤", "gt": ">", "ge": "≥"}
        term = "(" + lean(args[0]) + " " + symbols[op] + " " + lean(args[1]) + ")"
        return "(decide " + term + ")" if op in {"lt", "le", "gt", "ge"} else term
    if op == "not":
        return "(!" + lean(args[0]) + ")"
    if op == "if":
        return "(if " + lean(args[0]) + " then\n  " + lean(args[1]) + "\nelse\n  " + lean(args[2]) + ")"
    if op == "lambda":
        return "(fun " + lean(args[0]) + " => " + lean(args[1]) + ")"
    if op == "length":
        return "(" + lean(args[0]) + ").length"
    if op == "empty":
        return "(" + lean(args[0]) + ").isEmpty"
    if op == "last":
        return "(" + lean(args[0]) + ").getLast?"
    if op == "optionMap":
        return "(" + lean(args[0]) + ").map " + lean(args[1])
    if op in {"any", "all", "filter", "map"}:
        return "((" + lean(args[0]) + ")." + op + " " + lean(args[1]) + ")"
    if op in {"take", "drop"}:
        return "((" + lean(args[0]) + ")." + op + " " + lean(args[1]) + ")"
    if op == "windows2":
        values = lean(args[0])
        return "(" + values + ".zip " + values + ".tail)"
    if op == "windowField":
        return "(" + lean(args[0]) + ")." + str(args[1] + 1)
    if op == "member":
        return "(" + lean(args[0]) + " " + lean(args[1]) + ")"
    if op == "sequenceEq":
        return "(sourceSequenceEqBy eventEq " + lean(args[0]) + " " + lean(args[1]) + ")"
    if op == "search":
        return "(findPosition " + lean(args[2]) + " " + lean(args[0]) + " " + lean(args[1]) + ")"
    if op == "mapError":
        return "(" + lean(args[0]) + ").mapError " + lean(args[1])
    if op == "lookup":
        return "(" + lean(args[0]) + ")[" + lean(args[1]) + "]?"
    if op == "matchOption":
        return "(match " + lean(args[0]) + " with\n| none => " + lean(args[1]) + "\n| some " + lean(args[2]) + " => " + lean(args[3]) + ")"
    if op == "matchResult":
        return "(match " + lean(args[0]) + " with\n| .ok " + lean(args[1]) + " => " + lean(args[2]) + "\n| .error " + lean(args[3]) + " => " + lean(args[4]) + ")"
    raise ValueError("Unsupported emitted inspector expression " + op)


HELPERS = """
structure StreamEvent where
  streamId : String
  event : Event
  position : Nat
  deriving DecidableEq

def sourceSequenceEqBy {A : Type} (compare : A → A → Bool) : List A → List A → Bool
  | [], [] => true
  | a :: rest, b :: remaining => compare a b && sourceSequenceEqBy compare rest remaining
  | _, _ => false
"""


def render_inspection(crate, eq_crate=None):
    expression = inspect_projection(crate)
    equality = Inspector(eq_crate or crate)
    functions = [function for function in equality.crate.functions
                 if function and name(function) == EVENT_EQ]
    if len(functions) != 1:
        raise ValueError("Unsupported missing or ambiguous inspector Event equality body")
    function, = functions
    eq_expression = equality.evaluate(function, [atom("left", "Event"), atom("right", "Event")])
    return "\ndef sourceEventEq (left right : Event) : Bool :=\n  " + lean(eq_expression) + "\n" + HELPERS + """
def inspectWith
    (eventEq : Event → Event → Bool)
    (findPosition : (StreamEvent → Nat) → List StreamEvent → Nat → Except String Nat)
    (streamId : String) (batch : List Event) (ids : Nat → Bool)
    (guard : Option Nat) (head : Option Nat) (events : List StreamEvent) :
    Except String (Option Nat) :=
  """ + lean(expression) + "\n"
