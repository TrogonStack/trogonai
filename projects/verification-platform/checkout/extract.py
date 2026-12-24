"""Read the pinned compiler's LLBC. Abort on operations outside the payment fragment."""

import sys
from itertools import product
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scheduler-proof"))
from llbc import IDENTIFIER, Crate, Value, name
from setup import RUST, check

sys.path.pop(0)

__all__ = ["RUST", "charon", "expect", "project"]

PREFIX = "checkout_verification::"
CODEC = "trogon_decider::event::codec::"
TYPE = "checkout.payment.v1"
STATES = ("New", "Pending", "Uncertain", "Authorized", "Declined", "Captured")
COMMANDS = ("Request", "Authorize", "Decline", "Timeout", "Capture")
EVENTS = ("Requested", "Authorized", "Declined", "TimedOut", "Captured")


def expect(condition, reason):
    if not condition:
        raise ValueError(reason)


def charon(destination):
    return [
        check() / "charon",
        "cargo",
        "--preset=aeneas",
        "--sysroot",
        "default",
        "--error-on-warnings",
        "--dest-file",
        destination,
        "--",
        "--locked",
        "--lib",
    ]


class PaymentCrate(Crate):
    def implementation(self, owner, trait, method):
        fn = self.method(PREFIX + method, PREFIX + owner)
        impl = fn["item_meta"]["name"][-2]["Impl"]["Trait"]
        decl = self.ir["trait_impls"][impl]["impl_trait"]["id"]
        expect(
            name(self.ir["trait_decls"][decl]) == trait,
            f"unexpected trait for {method}",
        )
        return fn

    def call(self, target, args):
        callee = name(self.functions[target["kind"]["Fun"]])
        match callee, args:
            case "alloc::string::deref", [order] if order is IDENTIFIER:
                return order
            case "trogon_decider::decision::event", [Value(tag, ())] if tag in EVENTS:
                return Value("One", (Value(tag),))
            case "alloc::boxed::new" | "alloc::slice::into_vec", [bytes() as data]:
                return data
            case "core::cmp::impls::ne", [str() as actual, str() as expected] if (
                expected == TYPE
            ):
                return actual != expected
            case "core::slice::index::index", [0, bytes() as data] if len(data) == 1:
                return data[0]
        raise ValueError(f"unsupported payment call {callee}")

    def codec(self, fn, arg):
        # Restrict slice operations to length == 1 followed by index zero.
        slots = {1: arg}

        def place(p):
            match p["kind"]:
                case {"Local": index}:
                    return slots[index]
                case {"Projection": [base, "Deref"]}:
                    return place(base)
                case {"Projection": [base, {"Field": [None, i]}]}:
                    return place(base).fields[i]
                case {"Projection": [base, "PtrMetadata"]} if isinstance(
                    place(base), bytes
                ):
                    return len(place(base))
                case {"Global": {"id": i}}:
                    return self.constant(self.ir["global_decls"][i]["value"])
            raise ValueError("unsupported codec place")

        def read(op):
            match op:
                case {"Copy": p} | {"Move": p}:
                    return place(p)
                case {"Const": ref}:
                    return self.constant(ref)
            raise ValueError("unsupported codec operand")

        def value(expr):
            match expr:
                case {"Use": [op, _]}:
                    return read(op)
                case {"Ref": {"place": p, "kind": "Shared"}} | {
                    "RawPtr": {"place": p, "kind": "Shared"}
                }:
                    return place(p)
                case {"Aggregate": [{"Adt": [adt, variant, None]}, fields]}:
                    return Value(self.variant(adt, variant), tuple(map(read, fields)))
                case {"Aggregate": [{"Array": [_, size, None]}, [op]]} if (
                    self.constant(size) == 1
                ):
                    return bytes([read(op)])
                case {"UnaryOp": [{"Cast": {"Unsize": [_, _, {"Length": size}]}}, op]}:
                    data = read(op)
                    expect(len(data) == self.constant(size), "incorrect slice length")
                    return data
                case {"BinaryOp": ["Eq", left, right]} if read(right) == 1:
                    return read(left) == 1
            raise ValueError("unsupported codec expression")

        def run(block):
            for statement in block["statements"]:
                match statement["kind"]:
                    case {"Assign": [{"kind": {"Local": i}}, expr]}:
                        slots[i] = value(expr)
                    case {"Call": {"call": call}}:
                        slots[call["dest"]["kind"]["Local"]] = self.call(
                            call["func"]["Regular"], list(map(read, call["args"]))
                        )
                    case {"Switch": {"data": data, "branches": branches}}:
                        match data["scrutinee"]:
                            case {"Discriminant": p}:
                                key = place(p).tag
                            case {"Value": op}:
                                key = read(op)
                            case _:
                                raise ValueError("unsupported codec branch")
                        cases = {self.constant(k): i for k, i in data["branches"]}
                        if run(branches[cases.get(key, data["fallback"])]):
                            return True
                    case "Return":
                        return True
                    case (
                        {"StorageLive": _}
                        | {"StorageDead": _}
                        | {"Borrowck": _}
                        | {"Drop": _}
                        | {"PlaceMention": _}
                    ):
                        continue
                    case _:
                        raise ValueError(
                            "unsupported codec instruction",
                            str(statement["kind"])[:180],
                        )
            return False

        expect(run(fn["body"]["Structured"]["body"]), "missing codec return")
        return slots[0]


def project(path):
    crate = PaymentCrate(path)
    for label, values in [("State", STATES), ("Command", COMMANDS), ("Event", EVENTS)]:
        variants = crate.declaration(PREFIX + label)["Enum"]
        expect(
            [v["name"] for v in variants] == list(values)
            and all(not v["fields"] for v in variants),
            f"changed {label} inventory",
        )
    for label, fields in [
        (PREFIX + "Payment", ["order", "command"]),
        (CODEC + "event_decode::EventData", ["event_type", "payload"]),
    ]:
        expect(
            [f["name"] for f in crate.declaration(label)["Struct"]] == fields,
            "changed record",
        )
    method = crate.implementation
    decide, stream, guard = [
        method("Payment", "trogon_decider::Decider", f)
        for f in ("decide", "stream_id", "WRITE_PRECONDITION")
    ]
    evolve = method("State", "trogon_decider::Evolve", "evolve")
    default = method("State", "core::default::Default", "default")
    encode = method("Event", CODEC + "event_encode::EventEncode", "encode")
    decode = method("Event", CODEC + "event_decode::EventDecode", "decode")
    event_type = method("Event", CODEC + "event_type::EventType", "event_type")
    expect(crate.evaluate(default) == Value("New"), "changed initial state")
    expect(crate.evaluate(guard) == Value("StreamUnchanged"), "changed write guard")
    result = {"decide": [], "evolve": [], "encode": [], "decode": []}
    for state, command in product(STATES, COMMANDS):
        payment = Value("Payment", (IDENTIFIER, Value(command)))
        expect(crate.evaluate(stream, payment) is IDENTIFIER, "changed stream identity")
        match crate.evaluate(decide, Value(state), payment):
            case Value("Ok", (Value("One", (Value(event, ()),)),)) if event in EVENTS:
                pass
            case Value("Err", (Value("Refused", ()),)):
                event = None
            case _:
                raise ValueError("unsupported decision")
        result["decide"].append([state, command, event])
    for state, event in product(STATES, EVENTS):
        match crate.evaluate(evolve, Value(state), Value(event)):
            case Value("Ok", (Value(target, ()),)) if target in STATES:
                pass
            case Value("Err", (Value("InvalidHistory", ()),)):
                target = None
            case _:
                raise ValueError("unsupported evolution")
        result["evolve"].append([state, event, target])
    for event in EVENTS:
        expect(
            crate.evaluate(event_type, Value(event)) == Value("Ok", (TYPE,)),
            "changed wire type",
        )
        match crate.codec(encode, Value(event)):
            case Value("Ok", (bytes() as data,)) if len(data) == 1:
                result["encode"].append([event, list(data)])
            case _:
                raise ValueError("unsupported encoding")
    for tag in range(256):
        match crate.codec(decode, Value("EventData", (TYPE, bytes([tag])))):
            case Value("Ok", (Value("Decoded", (Value(event, ()),)),)) if (
                event in EVENTS
            ):
                result["decode"].append([tag, event])
            case Value("Err", (Value("InvalidEnvelope", ()),)):
                pass
            case _:
                raise ValueError("unsupported decoding")
    for kind, data in [(TYPE, b""), (TYPE, b"ab"), ("unknown", bytes([1]))]:
        expect(
            crate.codec(decode, Value("EventData", (kind, data)))
            == Value("Err", (Value("InvalidEnvelope"),)),
            "accepted malformed envelope",
        )
    return result
