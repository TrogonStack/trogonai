"""Fail-closed LLBC field-flow evaluation with explicit container contracts."""
from dataclasses import dataclass

from source import RECORD, index, name


@dataclass(frozen=True)
class Atom:
    code: str


@dataclass(frozen=True)
class Value:
    adt: int
    variant: str
    fields: tuple = ()


@dataclass(frozen=True)
class Sequence:
    code: str
    item: object


@dataclass(frozen=True)
class Iterator:
    sequence: Sequence
    mapper: object = None


@dataclass(frozen=True)
class Predicate:
    operation: str
    arguments: tuple


@dataclass(frozen=True)
class Effect:
    operation: str
    arguments: tuple
    binding: str


@dataclass(frozen=True)
class Choice:
    predicate: Predicate
    no: object
    yes: object


class NeedControl(Exception):
    def __init__(self, predicate):
        self.predicate = predicate


def show(value):
    if isinstance(value, (Atom, Sequence)):
        return value.code
    if isinstance(value, str):
        return repr(value)
    raise ValueError(f"Unsupported field value {value}")


class Interpreter:
    def __init__(self, crate):
        self.crate = crate
        self.types = {}
        self.controls = {}
        self.contracts = {}
        self.header_insertions = None
        self.header_insert_function = None
        self.header_new_function = None

        def collect(value):
            if isinstance(value, dict):
                if "Value" in value and isinstance(value["Value"], list) and len(value["Value"]) == 2 and isinstance(value["Value"][0], int):
                    number, payload = value["Value"]
                    if isinstance(payload, dict) and set(payload) & {"Adt", "Ref", "Scalar", "FnPtr", "FnDef", "Never", "RawPtr", "TypeVar"}:
                        self.types[number] = payload
                for child in value.values():
                    collect(child)
            elif isinstance(value, list):
                for child in value:
                    collect(child)

        collect(crate.ir)
        self.validate_hash_set_effects()

    def validate_hash_set_effects(self):
        operations = []

        def inspect(block, owner):
            for statement in block["statements"]:
                kind = statement["kind"]
                if isinstance(kind, dict) and "Call" in kind:
                    target = kind["Call"]["call"]["func"].get("Regular", {}).get("kind", {})
                    if "Fun" in target:
                        path = name(self.crate.functions[target["Fun"]])
                        if path.startswith("std::collections::hash::set::"):
                            operations.append(path.rsplit("::", 1)[1])
                            if path.endswith("::insert"):
                                self.header_insert_function = owner
                            if path.endswith("::new"):
                                self.header_new_function = owner
                if isinstance(kind, dict) and "Switch" in kind:
                    for branch in kind["Switch"]["branches"]:
                        inspect(branch, owner)

        functions = [function for function in self.crate.functions if function and name(function).startswith(RECORD + "::")]
        if not functions:
            return
        for function in functions:
            if isinstance(function.get("body"), dict) and "Structured" in function["body"]:
                inspect(function["body"]["Structured"]["body"], function)
        if sorted(operations) != ["insert", "new"]:
            raise ValueError("Unsupported HashSet source effect inventory: " + repr(operations))
        signature = self.header_new_function["signature"]
        expected_result = ("core::result::Result<trogon_decider_runtime::event::Event,"
                           "trogon_scheduler::processor::execution::wakeup::journal::WakeupJournalError>")
        if (len(signature["inputs"]) != 2 or self.type_description(signature["inputs"][1]) != "(" + RECORD + "::StoredEvent)"
                or self.type_description(signature["output"]) != expected_result):
            raise ValueError("Unsupported HashSet construction effect outside per-event decoder")

    def choose(self, operation, *arguments):
        predicate = Predicate(operation, tuple(arguments))
        if predicate not in self.controls:
            raise NeedControl(predicate)
        return self.controls[predicate]

    def explore(self, function, *arguments, header_predicate=False):
        saved = self.controls

        def visit(controls):
            self.controls = controls
            previous_insertions = self.header_insertions
            if header_predicate:
                self.header_insertions = []
            try:
                result = self.evaluate(function, *arguments)
                if header_predicate and self.header_insertions != [Atom("h.1")]:
                    raise ValueError("Unsupported HashSet duplicate predicate effect count or key")
                return result
            except NeedControl as needed:
                no = visit({**controls, needed.predicate: False})
                yes = visit({**controls, needed.predicate: True})
                return no if no == yes else Choice(needed.predicate, no, yes)
            finally:
                self.header_insertions = previous_insertions
        try:
            return visit({})
        finally:
            self.controls = saved

    def comparison(self, operation, left, right):
        if isinstance(left, bool) != isinstance(right, bool):
            raise ValueError("Unsupported mixed boolean comparison")
        if left == right:
            return operation in {"Eq", "Le", "Ge"}
        if isinstance(left, (int, bool, str)) and isinstance(right, type(left)):
            return {"Eq": lambda: left == right, "Ne": lambda: left != right,
                    "Le": lambda: left <= right, "Lt": lambda: left < right,
                    "Ge": lambda: left >= right, "Gt": lambda: left > right}[operation]()
        return self.choose(operation, left, right)

    def ty(self, reference):
        return reference["Value"][1] if "Value" in reference else self.types[reference["Deduplicated"]]

    def declaration(self, path):
        return next((i, d) for i, d in enumerate(self.crate.decls) if d and name(d) == path)

    def type_description(self, reference):
        value = self.ty(reference)
        if "Scalar" in value:
            scalar = value["Scalar"]
            if "Integer" in scalar:
                return next(iter(scalar["Integer"].values())).lower()
            return str(scalar)
        if "Adt" in value:
            adt = value["Adt"]
            arguments = [self.type_description(argument) for argument in adt["generics"]["types"]]
            if adt.get("builtin") == "Tuple":
                return "(" + ",".join(arguments) + ")"
            target = name(self.crate.decls[adt["id"]])
            return target + ("<" + ",".join(arguments) + ">" if arguments else "")
        raise ValueError(f"Unsupported source field type {value}")

    def structure(self, path, values):
        number, declaration = self.declaration(path)
        fields = declaration["kind"]["Struct"]
        if {field["name"] for field in fields} != set(values):
            raise ValueError(f"Source structure fields changed in {path}")
        return Value(number, path.rsplit("::", 1)[-1], tuple(values[field["name"]] for field in fields))

    def closure(self, closure):
        candidates = []
        for function in self.crate.functions:
            if not function or not name(function).endswith(("::call_mut", "::call_once")):
                continue
            argument = self.ty(function["signature"]["inputs"][0])
            if "Ref" in argument:
                argument = self.ty(argument["Ref"][1])
            if argument.get("Adt", {}).get("id") == closure.adt:
                candidates.append(function)
        mutable = [function for function in candidates if name(function).endswith("::call_mut")]
        candidates = mutable or candidates
        if len(candidates) != 1:
            raise ValueError(f"Expected one compiler closure body for {closure.adt}")
        return candidates[0]

    def call_closure(self, closure, item):
        return self.evaluate(self.closure(closure), closure, Value(0, "Tuple", (item,)))

    def effect(self, effect, successful):
        if self.choose("effect", effect):
            return Value(-1, "Ok", (successful,))
        return Value(-1, "Err", (Value(-1, "Rejected"),))

    def call(self, target, arguments):
        if "Fun" not in target["kind"]:
            raise ValueError("Unsupported indirect source call")
        function = self.crate.functions[target["kind"]["Fun"]]
        path = name(function)
        if path in self.contracts:
            return self.contracts[path](*arguments)
        if path == "alloc::vec::new":
            return Atom("[]")
        if path == "std::collections::hash::set::new":
            if self.header_insertions is not None:
                raise ValueError("Unsupported HashSet construction effect inside duplicate predicate")
            return Value(-1, "HashSet")
        if path == "std::collections::hash::set::insert":
            if arguments[0] != Value(-1, "HashSet"):
                raise ValueError("Unsupported source set")
            if self.header_insertions is None:
                raise ValueError("Unsupported HashSet insertion effect outside duplicate predicate")
            self.header_insertions.append(arguments[1])
            if len(self.header_insertions) != 1:
                raise ValueError("Unsupported HashSet repeated insertion effect in duplicate predicate")
            return self.choose("freshName", arguments[1])
        if path == "trogon_decider_runtime::headers::header_map::from_entries":
            return self.effect(Effect("restoreHeaders", (arguments[0],), "_headers"), Atom("_headers"))
        if path == "core::result::branch":
            result, = arguments
            if result.variant == "Ok":
                return Value(-1, "Continue", result.fields)
            if result.variant == "Err":
                return Value(-1, "Break", (result,))
            raise ValueError("Unsupported source residual")
        if path == "core::result::from_residual":
            result, = arguments
            if result.variant != "Err":
                raise ValueError("Unsupported source residual conversion")
            return result
        if path.startswith("trogon_scheduler::processor::execution::wakeup::journal::record::"):
            return self.evaluate(function, *arguments)
        if path == "trogon_scheduler_domain::commands::domain::schedule_id::clone":
            return arguments[0]
        if path == "trogon_decider_runtime::command_id::event_id":
            return Atom("(deriveEvent " + show(arguments[0]) + " " + show(arguments[1]) + ")")
        if path == "core::iter::traits::iterator::Iterator::enumerate":
            iterator, = arguments
            if not isinstance(iterator, Iterator) or iterator.mapper is not None:
                raise ValueError("Unsupported source enumeration")
            return Iterator(Sequence(iterator.sequence.code, Value(0, "Tuple", (Atom("index"), iterator.sequence.item))))
        if path in {"core::iter::traits::iterator::Iterator::any", "core::slice::iter::any"}:
            iterator, callback = arguments
            if not isinstance(iterator, Iterator) or iterator.mapper is not None:
                raise ValueError("Unsupported source existential predicate")
            body = self.closure(callback)
            condition = self.explore(body, callback, Value(0, "Tuple", (iterator.sequence.item,)),
                                     header_predicate=body is self.header_insert_function)
            if isinstance(condition, Choice) and condition.predicate.operation == "freshName":
                if condition.no is not True or condition.yes is not False or condition.predicate.arguments != (Atom("h.1"),):
                    raise ValueError("Unsupported duplicate-header source predicate")
                return self.choose("duplicates", iterator.sequence)
            return self.choose("any", iterator.sequence, condition)
        if path == "trogon_scheduler_domain::commands::domain::schedule_id::storage_key":
            return Atom("(renderSchedule " + show(arguments[0]) + ")")
        if path == "serde_json::ser::to_vec":
            return Value(-1, "Ok", (Value(-1, "Serialized", (arguments[0],)),))
        if path == "core::result::map_err":
            result, mapper = arguments
            if result.variant == "Ok":
                return result
            if result.variant == "Err":
                return Value(-1, "Err", (self.call_closure(mapper, result.fields[0]),))
            raise ValueError("Unsupported source result mapping")
        if path == "alloc::vec::is_empty":
            return self.choose("empty", arguments[0])
        if path in {"alloc::string::is_empty", "core::str::is_empty"}:
            return self.choose("emptyString", arguments[0])
        if path in {"trogon_decider_runtime::command_id::eq", "trogon_scheduler_domain::commands::domain::schedule_id::eq",
                    "trogon_decider_runtime::stream::append_stream::eq", "alloc::vec::partial_eq::eq"}:
            return self.comparison("Eq", *arguments)
        if path in {"core::cmp::PartialEq::eq", "core::cmp::PartialEq::ne"}:
            return self.comparison("Eq" if path.endswith("::eq") else "Ne", *arguments)
        if path in {"core::cmp::PartialOrd::le", "core::cmp::PartialOrd::lt"}:
            return self.comparison("Le" if path.endswith("::le") else "Lt", *arguments)
        if path == "core::option::is_some_and":
            option, callback = arguments
            return False if option.variant == "None" else self.call_closure(callback, option.fields[0])
        if path in {"alloc::string::clone", "alloc::vec::clone", "alloc::vec::deref",
                    "alloc::string::to_owned", "alloc::str::to_owned", "alloc::borrow::ToOwned::to_owned",
                    "trogon_decider_runtime::headers::header_name::as_str",
                    "trogon_decider_runtime::headers::header_value::as_str"}:
            return arguments[0]
        if path == "trogon_decider_runtime::headers::header_map::iter":
            return Iterator(arguments[0])
        if path in {"core::slice::iter", "alloc::vec::into_iter"}:
            return Iterator(arguments[0])
        if path == "core::iter::traits::iterator::Iterator::map":
            iterator, mapper = arguments
            if not isinstance(iterator, Iterator) or iterator.mapper is not None:
                raise ValueError("Unsupported nested iterator mapper")
            return Iterator(iterator.sequence, mapper)
        if path == "core::iter::traits::iterator::Iterator::collect":
            iterator, = arguments
            if not isinstance(iterator, Iterator) or iterator.mapper is None:
                raise ValueError("Expected a compiler-derived map before collect")
            body = self.closure(iterator.mapper)
            projected = self.explore(body, iterator.mapper, Value(0, "Tuple", (iterator.sequence.item,)))
            if isinstance(projected, Choice) or (isinstance(projected, Value) and projected.variant in {"Ok", "Err"}):
                if body is not self.header_new_function:
                    raise ValueError("Unsupported HashSet fresh-set effect outside decoded event mapper")
                effect = Effect("mapM", (iterator.sequence, projected), "_decodedEvents")
                result_event = self.structure("trogon_decider_runtime::event::Event", {
                    "id": Atom("e.id"), "type": Atom("e.type"), "content": Atom("e.content"), "headers": Atom("e.headers"),
                })
                return self.effect(effect, Sequence("_decodedEvents", result_event))
            if isinstance(projected, Value) and projected.variant == "Tuple" and projected.fields == iterator.sequence.item.fields:
                return iterator.sequence
            return ("map", iterator.sequence, projected)
        raise ValueError(f"Unsupported LLBC call {path}")

    def evaluate(self, function, *arguments):
        if not isinstance(function["body"], dict) or "Structured" not in function["body"]:
            raise ValueError("Source function has no complete structured body")
        body = function["body"]["Structured"]
        if body["locals"]["arg_count"] != len(arguments):
            raise ValueError("Wrong source argument count")
        slots = dict(enumerate(arguments, start=1))

        def place(reference):
            kind = reference["kind"]
            if "Local" in kind:
                return slots[kind["Local"]]
            if "Projection" in kind:
                base, projection = kind["Projection"]
                value = place(base)
                if projection == "Deref":
                    return value
                if isinstance(projection, dict) and "Field" in projection:
                    return value.fields[projection["Field"][1]]
            raise ValueError(f"Unsupported source place {kind}")

        def operand(argument):
            if "Move" in argument or "Copy" in argument:
                return place(next(iter(argument.values())))
            if "Const" in argument:
                return self.crate.constant(argument["Const"])
            raise ValueError(f"Unsupported source operand {argument}")

        def expression(value):
            if "Use" in value:
                return operand(value["Use"][0])
            if "Ref" in value:
                return place(value["Ref"]["place"])
            if "BinaryOp" in value:
                operation, left, right = value["BinaryOp"]
                if operation not in {"Eq", "Ne", "Le", "Lt", "Ge", "Gt"}:
                    raise ValueError(f"Unsupported source binary operation {operation}")
                return self.comparison(operation, operand(left), operand(right))
            if "UnaryOp" in value:
                operation, argument = value["UnaryOp"]
                if operation != "Not":
                    raise ValueError("Unsupported source unary operation")
                result = operand(argument)
                if not isinstance(result, bool):
                    raise ValueError("Unsupported source unary operand")
                return not result
            if "Aggregate" in value:
                aggregate, fields = value["Aggregate"]
                if "Adt" not in aggregate:
                    raise ValueError("Unsupported source aggregate")
                adt, variant, extra = aggregate["Adt"]
                if extra is not None:
                    raise ValueError("Unsupported source aggregate metadata")
                declaration = self.crate.decls[adt["id"]]
                if adt.get("builtin") == "Tuple":
                    constructor = "Tuple"
                elif declaration["kind"] == "Opaque":
                    if name(declaration) != "trogon_scheduler::processor::execution::wakeup::journal::WakeupJournalError":
                        raise ValueError("Unsupported opaque source aggregate")
                    constructor = "Rejected"
                else:
                    constructor = self.crate.variant(adt, variant)
                return Value(adt["id"], constructor, tuple(map(operand, fields)))
            raise ValueError(f"Unsupported source expression {value}")

        def execute(block):
            for statement in block["statements"]:
                kind = statement["kind"]
                if isinstance(kind, dict) and "Assign" in kind:
                    destination, value = kind["Assign"]
                    if "Local" not in destination["kind"]:
                        raise ValueError("Unsupported mutation of source data")
                    slots[destination["kind"]["Local"]] = expression(value)
                elif isinstance(kind, dict) and "Call" in kind:
                    call = kind["Call"]["call"]
                    slots[call["dest"]["kind"]["Local"]] = self.call(call["func"]["Regular"], list(map(operand, call["args"])))
                elif isinstance(kind, dict) and "Switch" in kind:
                    switch = kind["Switch"]
                    scrutinee = switch["data"]["scrutinee"]
                    if "Discriminant" in scrutinee:
                        key = place(scrutinee["Discriminant"]).variant
                    elif "Value" in scrutinee:
                        key = operand(scrutinee["Value"])
                        if not isinstance(key, bool):
                            raise ValueError("Unsupported source value switch")
                    else:
                        raise ValueError("Unsupported source switch")
                    cases = {self.crate.constant(value): branch for value, branch in switch["data"]["branches"]}
                    branch = cases.get(key, switch["data"]["fallback"])
                    if execute(switch["branches"][branch]):
                        return True
                elif kind == "Return":
                    return True
                elif isinstance(kind, dict) and set(kind) & {"StorageLive", "StorageDead", "Drop", "Borrowck", "PlaceMention"}:
                    continue
                else:
                    raise ValueError(f"Unsupported source statement {kind}")
            return False
        if execute(body["body"]):
            return slots[0]
        raise ValueError("Source function did not return")
