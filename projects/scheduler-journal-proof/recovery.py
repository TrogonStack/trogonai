"""Residualize the unchanged generic recovery coroutine from pinned rustc MIR.

This is a trusted, deliberately partial projection. Library collection/clone
semantics and backend receipts remain explicit contracts. Unsupported source,
state layouts, or suspension provenance fail closed.
"""
import re

from caller import (Caller, Choice, UnsupportedCaller, Value, View,
                    _constructor, _invocation, _operation, _place, _split, _value,
                    functions, statements)
from history import Inspector
from source import name


class UnsupportedRecovery(UnsupportedCaller):
    pass


class Recovery(Caller):
    def __init__(self, text, inspect_crate):
        inspector = Inspector(inspect_crate)
        schemas = inspector.schemas
        self.fields = {
            "Request": tuple({"stream_id": ("scheduleId", "Nat"),
                              "stream_write_precondition": ("guard", "Guard"),
                              "events": ("events", "Events")}[field]
                             for field in schemas["AppendStreamRequest"]),
            "Event": tuple({"id": ("id", "Nat"), "type": ("typeName", "String"),
                            "content": ("content", "Payload"), "headers": ("headers", "HeaderEntries")}[field]
                           for field in schemas["Event"]),
            "Response": tuple({"stream_position": ("position", "Nat")}[field]
                              for field in schemas["AppendStreamResponse"]),
        }
        guards = [decl for decl in inspect_crate.decls if decl and
                  name(decl).endswith("::stream::append_stream::StreamWritePrecondition")]
        if len(guards) != 1 or not isinstance(guards[0]["kind"], dict) or [variant["name"] for variant in guards[0]["kind"]["Enum"]] != ["Any", "StreamExists", "NoStream", "At"]:
            raise UnsupportedRecovery("unsupported recovery guard discriminants")
        for offset, variant in enumerate(guards[0]["kind"]["Enum"]):
            expected_types = ["trogon_decider_runtime::stream::stream_position::StreamPosition"] if offset == 3 else []
            if (variant.get("id") != offset or variant.get("discriminant") != {"Signed": ["Isize", str(offset)]} or
                    [inspector.describe(field["ty"]) for field in variant["fields"]] != expected_types):
                raise UnsupportedRecovery("unsupported recovery guard payload or discriminant metadata")
        reads = [decl for decl in inspect_crate.decls if decl and
                 name(decl).endswith("::stream::read_stream::ReadStreamRequest")]
        read_from = [decl for decl in inspect_crate.decls if decl and
                     name(decl).endswith("::stream::read_stream::ReadFrom")]
        if len(reads) != 1 or not isinstance(reads[0]["kind"], dict):
            raise UnsupportedRecovery("unsupported recovery read request source layout")
        read_fields = reads[0]["kind"].get("Struct", [])
        expected_read_types = {"stream_id": "&T0", "from": "trogon_decider_runtime::stream::read_stream::ReadFrom"}
        if (set(field["name"] for field in read_fields) != set(expected_read_types) or
                len(read_fields) != 2 or any(inspector.describe(field["ty"]) != expected_read_types[field["name"]]
                                             for field in read_fields)):
            raise UnsupportedRecovery("unsupported recovery read request fields or types")
        self.read_fields = [field["name"] for field in read_fields]
        self.fields["ReadRequest"] = tuple({"stream_id": ("streamId", "Nat"), "from": ("from", "From")}[field]
                                            for field in self.read_fields)
        if (len(read_from) != 1 or not isinstance(read_from[0]["kind"], dict) or
                [variant["name"] for variant in read_from[0]["kind"].get("Enum", [])] != ["Beginning", "Position"] or
                read_from[0]["kind"]["Enum"][0]["fields"]):
            raise UnsupportedRecovery("unsupported recovery read origin source layout")
        for offset, variant in enumerate(read_from[0]["kind"]["Enum"]):
            expected_types = ["trogon_decider_runtime::stream::stream_position::StreamPosition"] if offset == 1 else []
            if (variant.get("id") != offset or variant.get("discriminant") != {"Signed": ["Isize", str(offset)]} or
                    [inspector.describe(field["ty"]) for field in variant["fields"]] != expected_types):
                raise UnsupportedRecovery("unsupported recovery read origin payload or discriminant metadata")
        self.functions = functions(text, lambda label: label == "recover_append" or
                                   label.startswith("recover_append::{closure#0}"))
        if {function.name for function in self.functions} != {
                "recover_append", "recover_append::{closure#0}",
                *["recover_append::{closure#0}::{closure#" + str(i) + "}" for i in range(3)]}:
            raise UnsupportedRecovery("unsupported generic recovery function inventory")
        self.contracts = set()
        self.pending_checks = set()
        self.slots = {}
        self.readonly_mode = False
        self.closure_frames = []

    def select(self, suffix):
        label = "recover_append" + suffix
        candidates = [function for function in self.functions if function.name == label]
        if len(candidates) != 1:
            raise UnsupportedRecovery("missing or ambiguous recovery function " + label)
        return candidates[0]

    def read(self, place, state):
        if place[0] == "field":
            value = self.read(place[1], state)
            if value == _value("prepared", "Request") and self.fields["Request"][place[2]][0] == "guard":
                return self.guard_variant
        if place[0] == "variant":
            value = self.read(place[1], state)
            if value.ty == "Option" and place[2] == "Some":
                return value
        try:
            return super().read(place, state)
        except (AttributeError, IndexError, KeyError, TypeError) as error:
            raise UnsupportedRecovery("unsupported recovery place provenance") from error
        except UnsupportedCaller:
            if place[0] == "field":
                value = self.read(place[1], state)
                if value.ty == "Option":
                    if place[2] != 0:
                        raise UnsupportedRecovery("unsupported option field")
                    return _operation("optionGet", value, ty="Response")
            raise

    def expression(self, text, state):
        text = text.strip()
        if " (Transmute)" in text:
            cast = re.fullmatch(r"(.+) as (.+) \(Transmute\)", text)
            allowed = {"std::ptr::NonNull<std::task::Context<'_>>", "&mut std::task::Context<'_>"}
            if cast is None or cast.group(2) not in allowed or self.dereference(self.expression(cast.group(1), state), state) != _value("context", "Context"):
                raise UnsupportedRecovery("unsupported task-context transmute provenance")
            return _value("context", "Context")
        if text.startswith("discriminant(") and text.endswith(")"):
            value = self.read(_place(text[13:-1]), state)
            if value.kind == "constructor":
                tags = {"Any": 0, "StreamExists": 1, "NoStream": 2, "At": 3,
                        "Ok": 0, "Err": 1, "Some": 1, "None": 0}
                if value.args[0] in tags:
                    return Value("number", (tags[value.args[0]],), "Nat")
            if value.ty == "Option":
                return _operation("isSome", value)
        if text.startswith("Ne(") and text.endswith(")"):
            operands = _split(text[3:-1], ",")
            if len(operands) != 2:
                raise UnsupportedRecovery("unsupported recovery inequality")
            return _operation("not", _operation("equal", *(self.expression(part, state) for part in operands)))
        if text in {"()", "(, )"}:
            return Value("record", ("Tuple", ()), "Tuple")
        if text.startswith("(") and text.endswith(",)"):
            fields = _split(text[1:-1], ",")
            if fields[-1] != "":
                raise UnsupportedRecovery("unsupported tuple")
            return Value("record", ("Tuple", tuple(self.expression(part, state) for part in fields[:-1])), "Tuple")
        if text == "ReadFrom::Beginning":
            return _constructor("Beginning")
        for tag in ("Any", "StreamExists", "NoStream"):
            if text == "StreamWritePrecondition::" + tag:
                return _constructor(tag)
        if text.startswith("AppendRecoveryError::"):
            return _value("failure", "Error")
        if text.startswith("std::option::Option::<StreamPosition>::None"):
            return _constructor("None")
        if text.startswith(("AppendStreamRequest::", "ReadStreamRequest::", "AppendStreamResponse {")):
            ty = ("Request" if text.startswith("AppendStreamRequest::") else
                  "ReadRequest" if text.startswith("ReadStreamRequest::") else "Response")
            start = text.find(" {")
            if start < 0 or not text.endswith("}"):
                raise UnsupportedRecovery("unsupported recovery request aggregate")
            fields = [_split(part, ": ") for part in _split(text[start + 2:-1], ",")]
            expected = {"Request": ["stream_id", "stream_write_precondition", "events"],
                        "ReadRequest": self.read_fields, "Response": ["stream_position"]}[ty]
            if [part[0] for part in fields] != expected or any(len(part) != 2 for part in fields):
                raise UnsupportedRecovery("unsupported recovery request field order")
            return Value("record", (ty, tuple(self.dereference(self.expression(part[1], state), state) for part in fields)), ty)
        return super().expression(text, state)

    def closure_value(self, closure, argument):
        candidates = [function for function in self.functions
                      if "(_1: " + closure.args[0] + "," in function.header or
                      "(_1: &" + closure.args[0] + ")" in function.header or
                      "(_1: &" + closure.args[0] + "," in function.header or
                      "(_1: &mut " + closure.args[0] + "," in function.header]
        if len(candidates) != 1:
            raise UnsupportedRecovery("unsupported recovery closure provenance")
        function, = candidates
        roles = {"recover_append::{closure#0}::{closure#0}": "ids",
                 "recover_append::{closure#0}::{closure#1}": "read",
                 "recover_append::{closure#0}::{closure#2}": "inspect"}
        if function.name not in roles:
            raise UnsupportedRecovery("unsupported recovery closure provenance")
        frame = {"role": roles[function.name], "calls": [], "result": None}
        self.closure_frames.append(frame)
        try:
            state = {("local", 1): View(closure), ("local", 2): argument}
            result = self.execute(function, 0, state, (), ())
            expected_count = 0 if frame["role"] == "ids" else 1
            if len(frame["calls"]) != expected_count or (expected_count and result != frame["result"]):
                raise UnsupportedRecovery("unsupported recovery closure effect inventory")
            return result
        finally:
            self.closure_frames.pop()

    def call(self, label, operands, state, trace):
        frame = self.closure_frames[-1] if self.closure_frames else None
        if frame is not None:
            allowed = (frame["role"] == "read" and label == "<S as StreamRead<Id>>::read_stream" or
                       frame["role"] == "inspect" and label.startswith("recover_append::inspect::<"))
            if not allowed:
                message = ("recovery read closure contains an unsupported external effect" if frame["role"] == "read"
                           else "unsupported recovery closure call")
                raise UnsupportedRecovery(message)
            if frame["calls"]:
                raise UnsupportedRecovery("unsupported recovery closure effect inventory")
            frame["calls"].append(label)
        args = [self.dereference(self.expression(operand, state), state) for operand in operands]
        self.contracts.add(label)
        if label == "<Vec<event::Event> as Deref>::deref" or label == "core::slice::<impl [event::Event]>::iter":
            return args[0], trace
        if label.startswith("<std::slice::Iter<'_, event::Event> as Iterator>::map::<EventId,"):
            mapped = self.closure_value(args[1], View(_value("event", "Event")))
            if mapped != _operation("field", _value("event", "Event"), "id", ty="Nat"):
                raise UnsupportedRecovery("recovery set mapper does not select original event IDs")
            return _operation("eventIds", args[0], ty="Ids"), trace
        if label.startswith("<std::iter::Map<") and label.endswith(" as Iterator>::collect::<HashSet<EventId>>"):
            if args[0].kind != "eventIds":
                raise UnsupportedRecovery("unsupported ID set provenance")
            return _operation("distinctIds", args[0].args[0], ty="Ids"), trace
        if label == "HashSet::<EventId>::is_empty":
            return _operation("empty", args[0]), trace
        if label in {"HashSet::<EventId>::len", "Vec::<event::Event>::len"}:
            return _operation("length", args[0], ty="Nat"), trace
        if " as Fn<" in label and label.endswith(">>::call"):
            closure, arguments = args
            if closure.kind != "closure" or arguments.kind != "record" or arguments.ty != "Tuple":
                raise UnsupportedRecovery("unsupported recovery closure call")
            fields = arguments.args[1]
            if len(fields) > 1:
                raise UnsupportedRecovery("unsupported recovery closure arity")
            result = self.closure_value(closure, fields[0] if fields else _value("unit", "Unit"))
            if result.kind == "future":
                if result.args[0] != "read":
                    raise UnsupportedRecovery("unexpected closure future")
                values = dict(zip(self.read_fields, result.args[1].args[1], strict=True))
                stream, origin = values["stream_id"], values["from"]
                ordinal = sum(action.kind == "readAction" for action in trace)
                if ordinal > 1:
                    raise UnsupportedRecovery("recovery issues more than two reads")
                return Value("future", ("read", ordinal, result.args[1]), "Future"), trace + (Value("readAction", (stream, origin)),)
            if result.kind == "inspection":
                request, ids, guard, history = result.args
                if request != _value("prepared", "Request") or ids != _operation("distinctIds", _operation("field", request, "events", ty="Events"), ty="Ids") or guard != self.guard:
                    raise UnsupportedRecovery("inspection changed the original request, ID set, or guard")
                ordinal = sum(action.kind == "readAction" for action in trace) - 1
                expected = _value("firstHistory" if ordinal == 0 else "secondHistory", "History")
                if ordinal not in {0, 1} or history != expected:
                    raise UnsupportedRecovery("inspection uses an unrelated history")
                prefix = "first" if ordinal == 0 else "second"
                option = _value(prefix + "Inspection", "Option")
                return Choice(_value(prefix + "InspectionOk", "Bool"), _constructor("Ok", option),
                              _constructor("Err", _value("failure", "Error"))), trace
            raise UnsupportedRecovery("unsupported closure result")
        if label == "<S as StreamRead<Id>>::read_stream":
            if len(args) != 2 or args[0] != _value("store", "Store") or args[1].ty != "ReadRequest":
                raise UnsupportedRecovery("unsupported read store or request")
            if frame is None or frame["role"] != "read":
                raise UnsupportedRecovery("unsupported recovery read closure provenance")
            result = Value("future", ("read", args[1]), "Future")
            frame["result"] = result
            return result, trace
        if label.startswith("recover_append::inspect::<"):
            if len(args) != 4:
                raise UnsupportedRecovery("unsupported inspection call")
            if frame is None or frame["role"] != "inspect":
                raise UnsupportedRecovery("unsupported recovery inspection closure provenance")
            result = Value("inspection", tuple(args))
            frame["result"] = result
            return result, trace
        if label == "<Vec<event::Event> as Clone>::clone":
            return args[0], trace
        if label == "Vec::<event::Event>::new" and not args:
            return _value("[]", "Events"), trace
        if label == "<S as StreamAppend<Id>>::append_stream":
            if len(args) != 2 or args[0] != _value("store", "Store") or args[1].ty != "Request":
                raise UnsupportedRecovery("unsupported append store or request")
            if any(action.kind == "appendAction" for action in trace):
                raise UnsupportedRecovery("recovery appends more than once")
            return Value("future", ("append", args[1]), "Future"), trace + (Value("appendAction", (args[1],)),)
        if label.endswith(" as IntoFuture>::into_future") or (label.startswith("Pin::<") and label.endswith("::new_unchecked")):
            if len(args) != 1 or args[0].kind != "future":
                raise UnsupportedRecovery("unsupported future wrapper provenance")
            return args[0], trace
        if label.endswith(" as std::future::Future>::poll"):
            if len(args) != 2 or args[1] != _value("context", "Context"):
                raise UnsupportedRecovery("unsupported recovery poll context")
            future = args[0]
            if future.kind != "future":
                raise UnsupportedRecovery("unsupported polled recovery future")
            if future.args[0] == "read":
                ordinal = future.args[1]
                prefix = "first" if ordinal == 0 else "second"
                condition, result = _value(prefix + "ReadOk", "Bool"), _value(prefix + "History", "History")
            elif future.args[0] == "append":
                condition = _value("appendOk", "Bool")
                result = Value("record", ("Response", (_value("acknowledged", "Nat"),)), "Response")
            else:
                raise UnsupportedRecovery("unsupported recovery poll")
            return Choice(condition, _constructor("Ready", _constructor("Ok", result)),
                          _constructor("Ready", _constructor("Err", _value("failure", "Error")))), trace
        if label.startswith("Result::<") and "::map_err::<" in label:
            if not label.endswith("::Read}>") or not operands[-1].endswith("::Read"):
                raise UnsupportedRecovery("unsupported read error transformation")
            return args[0], trace
        if label.endswith(" as Try>::branch"):
            if args[0].kind != "constructor" or args[0].args[0] not in {"Ok", "Err"}:
                raise UnsupportedRecovery("unsupported recovery Try input")
            return _constructor("Continue" if args[0].args[0] == "Ok" else "Break", *args[0].args[1]), trace
        if " as FromResidual<" in label and label.endswith(">::from_residual"):
            return _constructor("Err", _value("failure", "Error")), trace
        if label.startswith("std::option::Option::<AppendStreamResponse>::ok_or::<"):
            if args[0].ty != "Option":
                raise UnsupportedRecovery("unsupported final confirmation option")
            return Choice(_operation("isSome", args[0]),
                          _constructor("Ok", _operation("optionGet", args[0], ty="Response")),
                          _constructor("Err", args[1])), trace
        raise UnsupportedRecovery("unsupported recovery semantic call " + label)

    def set_layout(self, body):
        super().set_layout(body)
        declarations = re.findall(r"^        field (_s[0-9]+): .+;$", body.declarations, re.MULTILINE)
        if not declarations or len(set(declarations)) != len(declarations):
            raise UnsupportedRecovery("unsupported recovery saved field declarations")
        layouts = re.findall(r"[A-Za-z0-9]+\s*\(([0-9]+)\): \[([^\]]*)\]", body.declarations)
        if len({variant for variant, _ in layouts}) != len(layouts):
            raise UnsupportedRecovery("duplicate recovery coroutine variant")
        for _, fields in layouts:
            saved = fields.split(", ") if fields else []
            if len(saved) != len(set(saved)) or any(field not in declarations for field in saved):
                raise UnsupportedRecovery("unsupported recovery saved field alias or provenance")

    def project(self):
        self.pending_checks.clear()
        body = self.select("::{closure#0}")
        self.set_layout(body)
        if not self.slots:
            raise UnsupportedRecovery("missing recovery coroutine saved fields")
        results = {}
        for tag in ("Any", "StreamExists", "NoStream", "At"):
            self.guard_variant = _constructor(tag, _value("guardPosition", "Nat")) if tag == "At" else _constructor(tag)
            self.guard = _constructor("Some", _value("guardPosition", "Nat")) if tag == "At" else _constructor("None")
            initial = self.initial(self.select(""), [View(_value("store", "Store")), View(_value("prepared", "Request"))])
            results[tag] = self.execute(body, 0, initial, (), ())
        return results

    def execute(self, function, block, state, trace, seen, pending=None):
        if block in seen:
            raise UnsupportedRecovery("unsupported caller loop")
        seen = seen + (block,)
        parts = statements(function.blocks[block])
        for statement in parts[:-1]:
            assignment = _split(statement, " = ")
            if len(assignment) != 2:
                raise UnsupportedRecovery("unsupported MIR statement " + statement)
            destination, source = assignment
            if destination.startswith("discriminant("):
                address = self.address(_place(destination[13:-1]), state)
                state[("discriminant", address)] = self.expression(source, state)
            else:
                self.assign(_place(destination), self.expression(source, state), state)
        terminator = parts[-1]
        def proceed(target, changed=None, actions=None):
            return self.execute(function, target, dict(state) if changed is None else changed,
                                trace if actions is None else actions, seen, pending)
        if terminator == "return":
            result = self.read(("local", 0), state)
            if result.kind == "constructor" and result.args[0] == "Pending":
                if pending is None:
                    raise UnsupportedRecovery("unexpected suspension")
                return self.execute(function, 0, state, trace, (), (pending[0], pending[1], True))
            if pending is not None:
                raise UnsupportedRecovery("pending path failed to resume")
            if function.name != "recover_append::{closure#0}":
                if trace:
                    raise UnsupportedRecovery("unsupported recovery closure effect inventory")
                return result
            if result.kind == "record" and result.ty == "Coroutine":
                return result
            if result.kind == "constructor" and result.args[0] == "Ready":
                result = result.args[1][0]
            if result.kind != "constructor" or result.args[0] not in {"Ok", "Err"}:
                raise UnsupportedRecovery("unsupported caller return")
            if result.args[0] == "Err":
                return Value("failure", (trace,))
            return Value("success", (result.args[1][0], trace))
        if terminator == "unreachable":
            return Value("failure")
        if terminator.startswith("goto -> bb"):
            return proceed(int(terminator[10:]))
        if " -> " not in terminator:
            raise UnsupportedRecovery("unsupported semantic terminator")
        operation, targets = terminator.rsplit(" -> ", 1)
        if operation.startswith("switchInt("):
            condition = self.expression(operation[10:-1], state)
            cases = {}
            for case in _split(targets[1:-1], ","):
                tag, target = case.split(": ")
                cases[tag] = int(target[2:])
            if condition.kind in {"number", "boolean"}:
                return proceed(cases.get(str(int(condition.args[0])), cases.get("otherwise")))
            if condition.ty == "Bool" and set(cases) <= {"0", "1", "otherwise"}:
                yes, no = cases.get("1", cases.get("otherwise")), cases.get("0", cases.get("otherwise"))
                return _operation("if", condition, proceed(yes), proceed(no), ty="Outcome")
            raise UnsupportedRecovery("unsupported symbolic switch")
        normal = re.search(r"(?:return|success): bb([0-9]+)", targets)
        if normal is None:
            raise UnsupportedRecovery("no normal call destination")
        if operation.startswith("drop("):
            dropped = self.dereference(self.expression(operation[5:-1], state), state)
            if dropped.kind != "future" and dropped.ty not in {"Ids", "Error"}:
                raise UnsupportedRecovery("unsupported recovery drop provenance")
            return proceed(int(normal.group(1)))
        assignment = _split(operation, " = ")
        if len(assignment) != 2:
            raise UnsupportedRecovery("unsupported call assignment")
        destination, invocation = assignment
        label, operands = _invocation(invocation)
        if pending is not None and label.endswith(" as std::future::Future>::poll"):
            if not pending[2]:
                raise UnsupportedRecovery("nested poll while validating suspension")
            future = self.dereference(self.expression(operands[0], state), state)
            saved = {key: value for key, value in state.items() if key[0] not in {"local", "discriminant"}}
            if block != pending[0] or future != pending[1][0] or trace != pending[1][1] or saved != pending[1][2]:
                raise UnsupportedRecovery("resumption changes future or semantic actions")
            return Value("resumed")
        if function.name == "recover_append":
            raise UnsupportedRecovery("unsupported recovery constructor call")
        result, actions = self.call(label, operands, state, trace)
        if isinstance(result, Choice):
            future = self.dereference(self.expression(operands[0], state), state)
            saved = {key: value for key, value in state.items() if key[0] not in {"local", "discriminant"}}
            check = (function.name, block, future, actions, tuple(sorted(saved.items())))
            if check not in self.pending_checks and label.endswith(" as std::future::Future>::poll"):
                pending_state = dict(state)
                self.assign(_place(destination), _constructor("Pending"), pending_state)
                checked = self.execute(function, int(normal.group(1)), pending_state, actions, (),
                                       (block, (future, actions, saved), False))
                if checked != Value("resumed"):
                    raise UnsupportedRecovery("unsupported pending/resume path")
                self.pending_checks.add(check)
            yes_state, no_state = dict(state), dict(state)
            self.assign(_place(destination), result.yes, yes_state)
            self.assign(_place(destination), result.no, no_state)
            return _operation("if", result.condition, proceed(int(normal.group(1)), yes_state, actions),
                              proceed(int(normal.group(1)), no_state, actions), ty="Outcome")
        self.assign(_place(destination), result, state)
        return proceed(int(normal.group(1)), actions=actions)


def _lean(value):
    kind, args = value.kind, value.args
    if kind == "atom":
        aliases = {
            "firstReadOk": "recoveryIsOk first", "secondReadOk": "recoveryIsOk second",
            "appendOk": "recoveryIsOk ack", "acknowledged": "recoveryValue ack 0",
            "firstInspectionOk": "recoveryIsOk _firstChecked", "secondInspectionOk": "recoveryIsOk _secondChecked",
            "firstInspection": "recoveryValue _firstChecked none", "secondInspection": "recoveryValue _secondChecked none",
            "guardPosition": "_guardPosition",
        }
        return "(" + aliases[args[0]] + ")" if args[0] in aliases else args[0]
    if kind == "field":
        return "(" + _lean(args[0]) + ")." + args[1]
    if kind == "distinctIds":
        return "((" + _lean(args[0]) + ").map Event.id).eraseDups"
    if kind == "empty":
        return "(" + _lean(args[0]) + ").isEmpty"
    if kind == "length":
        return "(" + _lean(args[0]) + ").length"
    if kind == "equal":
        return "(" + _lean(args[0]) + " == " + _lean(args[1]) + ")"
    if kind == "not":
        return "(!" + _lean(args[0]) + ")"
    if kind == "isSome":
        return "(" + _lean(args[0]) + ").isSome"
    if kind == "optionGet":
        return "(" + _lean(args[0]) + ").getD 0"
    if kind == "if":
        return "(if " + _lean(args[0]) + " then\n  " + _lean(args[1]) + "\nelse\n  " + _lean(args[2]) + ")"
    if kind == "constructor":
        tag, fields = args
        variants = {"NoStream": "noStream", "At": "at", "Any": "any", "StreamExists": "streamExists", "Beginning": "beginning"}
        if tag in variants:
            return "(." + variants[tag] + (" " + " ".join(_lean(field) for field in fields) if fields else "") + ")"
    if kind in {"success", "failure"}:
        if kind == "success":
            response, trace = args
            if response.kind == "record" and response.ty == "Response":
                position = _lean(response.args[1][0])
            elif response.kind == "optionGet":
                position = _lean(response)
            else:
                raise UnsupportedRecovery("unsupported successful recovery response")
            result = ".ok (" + position + ")"
        else:
            if len(args) != 1:
                raise UnsupportedRecovery("unreachable recovery path reached")
            trace, = args
            result = ".error ()"
        return "{ result := " + result + ", actions := [" + ", ".join(_lean(action) for action in trace) + "] }"
    if kind == "readAction":
        return "(.read " + _lean(args[0]) + " " + _lean(args[1]) + ")"
    if kind == "appendAction":
        request, = args
        if request.kind != "record" or request.ty != "Request" or len(request.args[1]) != 3:
            raise UnsupportedRecovery("unsupported emitted append request")
        return "(.append " + " ".join(_lean(field) for field in request.args[1]) + ")"
    raise UnsupportedRecovery("unsupported emitted recovery value " + kind)


RECOVERY_TYPES = """import Inspect

namespace JournalSource

inductive RecoveryFrom where
  | beginning
  deriving DecidableEq

inductive RecoveryAction where
  | read (stream : Nat) (origin : RecoveryFrom)
  | append (stream : Nat) (guard : Guard) (events : List Event)
  deriving DecidableEq

structure RecoveryRead where
  head : Option Nat
  events : List StreamEvent
  deriving DecidableEq

structure RecoveryRun where
  actions : List RecoveryAction
  result : Except Unit Nat

def recoveryIsOk {E A : Type} : Except E A → Bool
  | .ok _ => true
  | .error _ => false

def recoveryValue {E A : Type} (value : Except E A) (fallback : A) : A :=
  match value with
  | .ok result => result
  | .error _ => fallback

def recoveryIds (prepared : Prepared) (id : Nat) : Bool :=
  (prepared.events.map Event.id).contains id

def recoveryGuard : Guard → Option Nat
  | .at position => some position
  | _ => none

def recoveryInspect
    (render : Nat → String)
    (findPosition : (StreamEvent → Nat) → List StreamEvent → Nat → Except String Nat)
    (prepared : Prepared) (history : RecoveryRead) : Except String (Option Nat) :=
  inspectWith sourceEventEq findPosition (render prepared.scheduleId) prepared.events
    (recoveryIds prepared) (recoveryGuard prepared.guard) history.head history.events

"""


def render_recovery(text, inspect_crate):
    recovery = Recovery(text, inspect_crate)
    branches = recovery.project()
    signature = """def recoverAppend
    (render : Nat → String)
    (findPosition : (StreamEvent → Nat) → List StreamEvent → Nat → Except String Nat)
    (prepared : Prepared) (first : Except Unit RecoveryRead) (ack : Except Unit Nat)
    (second : Except Unit RecoveryRead) : RecoveryRun :=
  let _firstChecked := recoveryInspect render findPosition prepared (recoveryValue first { head := none, events := [] })
  let _secondChecked := recoveryInspect render findPosition prepared (recoveryValue second { head := none, events := [] })
  match prepared.guard with
"""
    cases = {"Any": ".any", "StreamExists": ".streamExists", "NoStream": ".noStream", "At": ".at _guardPosition"}
    return RECOVERY_TYPES + signature + "\n".join("  | " + cases[tag] + " =>\n    " + _lean(branches[tag]).replace("\n", "\n    ") for tag in cases) + "\n\nend JournalSource\n"


def recovery_contracts(text, inspect_crate):
    recovery = Recovery(text, inspect_crate)
    recovery.project()
    return sorted(recovery.contracts)
