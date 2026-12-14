"""Fail-closed LLBC field-flow evaluation with explicit container contracts."""
from dataclasses import dataclass

from source import index, name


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

        def collect(value):
            if isinstance(value, dict):
                if "Value" in value and isinstance(value["Value"], list) and len(value["Value"]) == 2 and isinstance(value["Value"][0], int):
                    number, payload = value["Value"]
                    if isinstance(payload, dict) and set(payload) & {"Adt", "Ref", "Scalar", "FnPtr", "Never", "RawPtr", "TypeVar"}:
                        self.types[number] = payload
                for child in value.values():
                    collect(child)
            elif isinstance(value, list):
                for child in value:
                    collect(child)

        collect(crate.ir)

    def ty(self, reference):
        return reference["Value"][1] if "Value" in reference else self.types[reference["Deduplicated"]]

    def declaration(self, path):
        return next((i, d) for i, d in enumerate(self.crate.decls) if d and name(d) == path)

    def structure(self, path, values):
        number, declaration = self.declaration(path)
        fields = declaration["kind"]["Struct"]
        if {field["name"] for field in fields} != set(values):
            raise ValueError(f"Source structure fields changed in {path}")
        return Value(number, path.rsplit("::", 1)[-1], tuple(values[field["name"]] for field in fields))

    def closure(self, closure):
        candidates = []
        for function in self.crate.functions:
            if not function or not name(function).endswith("::call_mut"):
                continue
            argument = self.ty(function["signature"]["inputs"][0])
            if "Ref" in argument:
                argument = self.ty(argument["Ref"][1])
            if argument.get("Adt", {}).get("id") == closure.adt:
                candidates.append(function)
        if len(candidates) != 1:
            raise ValueError(f"Expected one compiler closure body for {closure.adt}")
        return candidates[0]

    def call_closure(self, closure, item):
        return self.evaluate(self.closure(closure), closure, Value(0, "Tuple", (item,)))

    def call(self, target, arguments):
        if "Fun" not in target["kind"]:
            raise ValueError("Unsupported indirect source call")
        function = self.crate.functions[target["kind"]["Fun"]]
        path = name(function)
        if path in {"alloc::string::clone", "alloc::vec::clone", "alloc::vec::deref",
                    "alloc::string::to_owned", "alloc::str::to_owned", "alloc::borrow::ToOwned::to_owned",
                    "trogon_decider_runtime::headers::header_name::as_str",
                    "trogon_decider_runtime::headers::header_value::as_str"}:
            return arguments[0]
        if path == "trogon_decider_runtime::headers::header_map::iter":
            return Iterator(arguments[0])
        if path == "core::slice::iter":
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
            projected = self.call_closure(iterator.mapper, iterator.sequence.item)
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
            if "Aggregate" in value:
                aggregate, fields = value["Aggregate"]
                if "Adt" not in aggregate:
                    raise ValueError("Unsupported source aggregate")
                adt, variant, extra = aggregate["Adt"]
                if extra is not None:
                    raise ValueError("Unsupported source aggregate metadata")
                constructor = "Tuple" if adt.get("builtin") == "Tuple" else self.crate.variant(adt, variant)
                return Value(adt["id"], constructor, tuple(map(operand, fields)))
            raise ValueError(f"Unsupported source expression {value}")

        for statement in body["body"]["statements"]:
            kind = statement["kind"]
            if isinstance(kind, dict) and "Assign" in kind:
                destination, value = kind["Assign"]
                if "Local" not in destination["kind"]:
                    raise ValueError("Unsupported mutation of source data")
                slots[destination["kind"]["Local"]] = expression(value)
            elif isinstance(kind, dict) and "Call" in kind:
                call = kind["Call"]["call"]
                slots[call["dest"]["kind"]["Local"]] = self.call(call["func"]["Regular"], list(map(operand, call["args"])))
            elif kind == "Return":
                return slots[0]
            elif isinstance(kind, dict) and set(kind) & {"StorageLive", "StorageDead", "Drop", "Borrowck", "PlaceMention"}:
                continue
            else:
                raise ValueError(f"Unsupported source statement {kind}")
        raise ValueError("Source function did not return")
