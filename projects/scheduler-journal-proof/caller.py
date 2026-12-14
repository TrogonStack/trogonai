"""Read the pinned compiler's recovery-caller control flow."""

from dataclasses import dataclass
import re


class UnsupportedCaller(ValueError):
    pass


@dataclass(frozen=True)
class Function:
    name: str
    blocks: dict[int, str]
    declarations: str = ""
    header: str = ""

    def successors(self, block):
        return _successors(self.blocks[block])


def functions(text, include=None):
    result = []
    for match in re.finditer(r"^fn (.+?)\(", text, re.MULTILINE):
        function_name = match.group(1)
        if include is not None and not include(function_name):
            continue
        line_end = text.find("\n", match.start())
        header = text[match.start():line_end]
        if not header.rstrip().endswith("{"):
            raise UnsupportedCaller("unsupported function header")
        start = text.rfind("{", match.start(), line_end)
        remaining = text[start:]
        remaining_masked = _masked(remaining)
        end = _closing(remaining_masked, 0)
        body = remaining[1:end]
        body_masked = remaining_masked[1:end]
        blocks = {}
        for block in re.finditer(r"^    bb([0-9]+)(?: \(cleanup\))?: \{", body_masked, re.MULTILINE):
            number = int(block.group(1))
            if number in blocks:
                raise UnsupportedCaller("duplicate basic block")
            opening = body_masked.find("{", block.start(), block.end())
            closing = _closing(body_masked, opening)
            blocks[number] = body[opening + 1:closing].strip()
        if not blocks or 0 not in blocks:
            raise UnsupportedCaller("function has no entry block")
        first_block = re.search(r"^    bb[0-9]+", body_masked, re.MULTILINE)
        fn = Function(function_name, blocks, body[:first_block.start()] if first_block else "", header)
        for block in blocks:
            for target in fn.successors(block):
                if target not in blocks:
                    raise UnsupportedCaller("missing control-flow target")
        result.append(fn)
    if not result:
        raise UnsupportedCaller("no caller functions")
    return tuple(result)


def _masked(text):
    token = re.compile(r'//[^\n]*|/\*.*?\*/|b?"(?:\\.|[^"\\\n])*"|b?\'(?:\\u\{[0-9a-fA-F_]+\}|\\.|[^\'\\\n])\'', re.DOTALL)
    return token.sub(lambda match: "".join("\n" if c == "\n" else " " for c in match.group()), text)


def _closing(text, opening):
    depth = 0
    for index in range(opening, len(text)):
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
            if depth == 0:
                return index
    raise UnsupportedCaller("unclosed compiler block")


def statements(text):
    masked = _masked(text)
    stack = []
    expected = {"(": ")", "[": "]", "{": "}"}
    result = []
    start = 0
    for index, char in enumerate(masked):
        if char in expected:
            stack.append(expected[char])
        elif char in ")]}":
            if not stack or stack.pop() != char:
                raise UnsupportedCaller("unbalanced compiler statement")
        elif char == ";" and not stack:
            if masked[start:index].strip():
                result.append(text[start:index].strip())
            start = index + 1
    if stack or masked[start:].strip():
        raise UnsupportedCaller("unterminated compiler statement")
    return result


def _successors(body):
    parts = statements(_masked(body))
    if not parts:
        raise UnsupportedCaller("missing terminator")
    term = parts[-1]
    if term in {"return", "unreachable", "resume", "abort", "unwind resume", "unwind unreachable"}:
        return ()
    if term.startswith("goto -> bb"):
        target = re.fullmatch(r"goto -> bb([0-9]+)", term)
        if target:
            return (int(target.group(1)),)
    if " -> " in term and not term.startswith(("asm", "inline_asm")):
        operation, destinations = term.rsplit(" -> ", 1)
        if (operation.startswith(("switchInt(", "assert(", "drop(", "yield(", "falseEdge", "falseUnwind"))
                or re.search(r"\([^\n]*\)$", operation)):
            targets = tuple(int(number) for number in re.findall(r"\bbb([0-9]+)\b", destinations))
            if targets or destinations in {"unwind continue", "unwind unreachable"} or destinations.startswith("unwind terminate("):
                return tuple(dict.fromkeys(targets))
    raise UnsupportedCaller("unsupported terminator: " + term)


@dataclass(frozen=True)
class Value:
    kind: str
    args: tuple = ()
    ty: str = ""


@dataclass(frozen=True)
class Reference:
    place: tuple


@dataclass(frozen=True)
class View:
    value: object


@dataclass(frozen=True)
class Choice:
    condition: Value
    yes: object
    no: object


def _value(label, ty):
    return Value("atom", (label,), ty)


def _operation(label, *args, ty="Bool"):
    return Value(label, args, ty)


def _constructor(tag, *fields):
    return Value("constructor", (tag, fields), "Option" if tag in {"Some", "None"} else "")


def _split(text, delimiter):
    masked = _masked(text)
    stack = []
    matching = {"(": ")", "[": "]", "{": "}", "<": ">"}
    start = 0
    result = []
    for offset, char in enumerate(masked):
        if char in matching:
            stack.append(matching[char])
        elif char in ")]}":
            if not stack or stack.pop() != char:
                raise UnsupportedCaller("unbalanced expression")
        elif char == ">" and stack and stack[-1] == ">" and (offset == 0 or masked[offset - 1] != "-"):
            stack.pop()
        elif not stack and masked.startswith(delimiter, offset):
            result.append(text[start:offset].strip())
            start = offset + len(delimiter)
    result.append(text[start:].strip())
    return result


def _outer(text):
    while text.startswith("("):
        depth = 0
        end = None
        for offset, char in enumerate(_masked(text)):
            if char == "(":
                depth += 1
            elif char == ")":
                depth -= 1
                if depth == 0:
                    end = offset
                    break
        if end != len(text) - 1:
            break
        text = text[1:-1].strip()
    return text


def _place(text):
    text = _outer(text.strip())
    parts = _split(text, ": ")
    if len(parts) > 1:
        text = parts[0]
    text = _outer(text)
    fields = _split(text, ".")
    if len(fields) > 1 and fields[-1].isdigit():
        return ("field", _place(".".join(fields[:-1])), int(fields[-1]))
    parts = _split(text, " as ")
    if len(parts) == 2:
        return ("variant", _place(parts[0]), parts[1])
    if text.startswith("*"):
        return ("deref", _place(text[1:]))
    if re.fullmatch(r"_[0-9]+", text):
        return ("local", int(text[1:]))
    raise UnsupportedCaller("unsupported place: " + text)


def _invocation(text):
    if not text.endswith(")"):
        raise UnsupportedCaller("unsupported call expression")
    masked = _masked(text)
    depth = 0
    for offset in range(len(masked) - 1, -1, -1):
        if masked[offset] == ")":
            depth += 1
        elif masked[offset] == "(":
            depth -= 1
            if depth == 0:
                arguments = text[offset + 1:-1].strip()
                return text[:offset], _split(arguments, ",") if arguments else []
    raise UnsupportedCaller("unsupported invocation")


RECORD_FIELDS = {
    "Entry": (("prepared", "Prepared"), ("revision", "Nat"), ("confirmed", "Option")),
    "Prepared": (("commandId", "Nat"), ("scheduleId", "Nat"), ("guard", "Guard"), ("events", "Events")),
    "Request": (("scheduleId", "Nat"), ("guard", "Guard"), ("events", "Events")),
    "Response": (("position", "Nat"),),
}


class Caller:
    def __init__(self, text, record_crate, inspect_crate):
        from history import FIELDS, Inspector
        from project import check_schema, validate_caller_accessors

        check_schema(record_crate)
        validate_caller_accessors(record_crate)
        schemas = Inspector(inspect_crate).schemas
        self.fields = dict(RECORD_FIELDS)
        self.fields["Request"] = tuple(({"stream_id": ("scheduleId", "Nat"),
                                         "stream_write_precondition": ("guard", "Guard"),
                                         "events": ("events", "Events")})[field]
                                       for field in schemas["AppendStreamRequest"])
        self.fields["Response"] = tuple(FIELDS["AppendStreamResponse"][field]
                                        for field in schemas["AppendStreamResponse"])
        self.functions = functions(text, lambda label: "wakeup/durable.rs" in label)
        self.contracts = set()
        self.pending_checks = set()
        self.slots = {}
        self.readonly_mode = False
        process = self.select("::process::{closure#0}")
        store_fields = set()
        for block in process.blocks.values():
            for statement in statements(block):
                assignment = _split(statement, " = ")
                if len(assignment) == 2 and assignment[1].startswith("PreparedStore::<'_, E, J> {"):
                    aggregate = assignment[1]
                    members = _split(aggregate[aggregate.index("{") + 1:-1], ",")
                    store_fields.add(tuple(_split(member, ": ")[0] for member in members))
        if len(store_fields) != 1 or set(next(iter(store_fields))) != {"event_store", "journal", "command_id"}:
            raise UnsupportedCaller("unsupported compiler PreparedStore layout")
        self.store_fields = next(iter(store_fields))

    def select(self, suffix):
        candidates = [function for function in self.functions if function.name.endswith(suffix)]
        if suffix.startswith("::append_stream"):
            candidates = [function for function in candidates
                          if "ReadOnlyConfirmed" in function.header]
        if len(candidates) != 1:
            raise UnsupportedCaller("ambiguous caller function " + suffix)
        return candidates[0]

    def dereference(self, value, state):
        while isinstance(value, (Reference, View)):
            value = self.read(value.place, state) if isinstance(value, Reference) else value.value
        return value

    def address(self, place, state):
        kind, *args = place
        if kind == "local":
            return place
        if kind == "deref":
            value = self.read(args[0], state)
            if isinstance(value, Reference):
                return value.place
            return None
        if kind in {"field", "variant"}:
            base = self.address(args[0], state)
            if kind == "field" and base and base[0] == "variant" and base[1] == ("coroutine",):
                variant = re.fullmatch(r"variant#([0-9]+)", base[2])
                if variant is None or (int(variant.group(1)), args[1]) not in self.slots:
                    raise UnsupportedCaller("unsupported coroutine layout projection")
                return ("saved", self.slots[(int(variant.group(1)), args[1])])
            return (kind, base, args[1]) if base is not None else None
        raise UnsupportedCaller("unsupported address")

    def read(self, place, state):
        address = self.address(place, state)
        if address in state:
            return state[address]
        if address and address[0] in {"saved", "local"}:
            raise UnsupportedCaller("read of uninitialized caller place " + str(place))
        kind, *args = place
        if kind == "deref":
            value = self.read(args[0], state)
            if isinstance(value, View):
                return value.value
        if kind == "variant":
            value = self.read(args[0], state)
            if value.kind == "constructor" and value.args[0] != args[1]:
                raise UnsupportedCaller("invalid enum projection")
            return value
        if kind == "field":
            value = self.read(args[0], state)
            if value.kind in {"record", "constructor", "closure"}:
                if args[1] >= len(value.args[-1]):
                    raise UnsupportedCaller("invalid caller field projection")
                return value.args[-1][args[1]]
            if value.ty in self.fields:
                label, ty = self.fields[value.ty][args[1]]
                return _operation("field", value, label, ty=ty)
        raise UnsupportedCaller("read of uninitialized caller place " + str(place))

    def assign(self, place, value, state):
        address = self.address(place, state)
        if address is None:
            raise UnsupportedCaller("write through unsupported reference")
        state[address] = value

    def expression(self, text, state):
        text = text.strip()
        for prefix in ("no_retag ", "copy ", "move "):
            if text.startswith(prefix):
                return self.expression(text[len(prefix):], state)
        if text.startswith("&"):
            return Reference(_place(text[5:] if text.startswith("&mut ") else text[1:]))
        if " (Transmute)" in text:
            if "std::task::Context" not in text:
                raise UnsupportedCaller("unsupported transmute")
            return _value("context", "Context")
        if text.startswith("discriminant(") and text.endswith(")"):
            place = _place(text[13:-1])
            address = self.address(place, state)
            if ("discriminant", address) in state:
                return state[("discriminant", address)]
            value = self.read(place, state)
            if value.kind == "constructor":
                tags = {"Ready": 0, "Pending": 1, "Continue": 0, "Break": 1, "Some": 1, "None": 0}
                return Value("number", (tags[value.args[0]],), "Nat")
            raise UnsupportedCaller("unsupported discriminant")
        if text in {"const true", "const false"}:
            return Value("boolean", (text == "const true",), "Bool")
        if text.startswith("Not(") and text.endswith(")"):
            operand = self.expression(text[4:-1], state)
            if operand.ty != "Bool":
                raise UnsupportedCaller("unsupported boolean negation")
            return _operation("not", operand)
        if re.fullmatch(r"[0-9]+", text):
            return Value("number", (int(text),), "Nat")
        if text.startswith("WakeupJournalError::"):
            return _value("failure", "Error")
        if text.startswith("{closure@"):
            end = text.find("}")
            descriptor = text[:end + 1]
            remaining = text[end + 1:].strip()
            fields = []
            if remaining:
                if not remaining.startswith("{") or not remaining.endswith("}"):
                    raise UnsupportedCaller("unsupported closure aggregate")
                for field in _split(remaining[1:-1], ","):
                    parts = _split(field, ": ")
                    if len(parts) != 2:
                        raise UnsupportedCaller("unsupported closure field")
                    fields.append(View(self.dereference(self.expression(parts[1], state), state)))
            return Value("closure", (descriptor, tuple(fields)))
        if text.startswith("{coroutine@"):
            end = text.find("}")
            remaining = text[end + 1:].strip()
            if not remaining.startswith("{") or not remaining.endswith("}"):
                raise UnsupportedCaller("unsupported coroutine aggregate")
            fields = []
            for field in _split(remaining[1:-1], ","):
                parts = _split(field, ": ")
                if len(parts) != 2:
                    raise UnsupportedCaller("unsupported coroutine field")
                fields.append(self.expression(parts[1], state))
            return Value("record", ("Coroutine", tuple(fields)), "Coroutine")
        if text.startswith("Poll::<") and text.endswith("::Pending"):
            return _constructor("Pending")
        if text.startswith(("Poll::<", "Result::<", "std::option::Option::<", "ReadOnlyConfirmed::", "std::future::ResumeTy(")) and text.endswith(")"):
            label, operands = _invocation(text)
            fields = tuple(self.expression(operand, state) for operand in operands)
            if label.endswith(("::Ok", "::Err", "::Ready", "::Some")):
                return _constructor(label.rsplit("::", 1)[1], *fields)
            if label.startswith("ReadOnlyConfirmed::"):
                return Value("record", ("ReadOnlyConfirmed", fields), "ReadOnlyConfirmed")
            if label == "std::future::ResumeTy":
                return Value("record", ("ResumeTy", fields), "ResumeTy")
        return self.read(_place(text), state)

    def closure(self, closure, argument, state):
        candidates = [function for function in self.functions if "(_1: " + closure.args[0] + "," in function.header]
        if len(candidates) != 1:
            raise UnsupportedCaller("unsupported caller closure body")
        return self.execute(candidates[0], 0, {("local", 1): closure, ("local", 2): argument}, (), ())

    def call(self, label, operands, state, trace):
        if self.readonly_mode:
            raise UnsupportedCaller("unsupported call in read-only append " + label)
        args = [self.dereference(self.expression(operand, state), state) for operand in operands]
        self.contracts.add(label)
        if label == "WakeupJournalEntry::prepared":
            return _operation("field", args[0], "prepared", ty="Prepared"), trace
        if label == "PreparedWakeup::request":
            return Value("record", ("Request", tuple(_operation("field", args[0], field, ty=ty)
                         for field, ty in self.fields["Request"])), "Request"), trace
        if label == "PreparedWakeup::command_id":
            return _operation("field", args[0], "commandId", ty="Nat"), trace
        if label == "WakeupJournalEntry::confirmed":
            return _operation("field", args[0], "confirmed", ty="Option"), trace
        if label.endswith(" as PartialEq>::ne"):
            if len(args) != 2 or args[0].ty != args[1].ty:
                raise UnsupportedCaller("unsupported comparison types")
            return _operation("not", _operation("equal", *args)), trace
        if label.startswith("std::option::Option::<StreamPosition>::is_some_and"):
            binder = _value("position", "Nat")
            body = self.closure(args[1], binder, state)
            return _operation("optionAny", args[0], binder, body), trace
        if label == "std::option::Option::<StreamPosition>::is_some":
            return _operation("isSome", args[0]), trace
        if label == "std::option::Option::<StreamPosition>::is_none":
            return _operation("not", _operation("isSome", args[0])), trace
        if label.startswith("recover_append::<"):
            store, request = args
            if request.ty != "Request":
                raise UnsupportedCaller("unsupported recovery request")
            readonly = store.ty == "ReadOnlyConfirmed"
            if not readonly and store.ty != "EventStore":
                raise UnsupportedCaller("unsupported recovery store")
            values = {field[0]: value for field, value in zip(self.fields["Request"], request.args[1], strict=True)}
            action = Value("recoverAction", (readonly, values["scheduleId"], values["guard"], values["events"]))
            return Value("future", ("recover", request), "Future"), trace + (action,)
        if label == "<J as WakeupAppendJournal>::confirm":
            if len(args) != 3 or args[0].ty != "Journal" or args[1].ty != "Entry" or args[2].ty != "Nat":
                raise UnsupportedCaller("unsupported journal confirmation")
            action = Value("confirmAction", (args[1], args[2]))
            return Value("future", ("confirm", args[1], args[2]), "Future"), trace + (action,)
        if label.endswith(" as std::future::IntoFuture>::into_future") or (label.startswith("Pin::<") and label.endswith("::new_unchecked")):
            return args[0], trace
        if label.endswith(" as futures::Future>::poll"):
            future = args[0]
            if future.kind != "future":
                raise UnsupportedCaller("unsupported polled future provenance")
            if future.args[0] == "recover":
                condition, result = _value("recoveryOk", "Bool"), Value("record", ("Response", (_value("recovered", "Nat"),)), "Response")
            elif future.args[0] == "confirm":
                condition, result = _value("confirmOk", "Bool"), _value("confirmed", "Entry")
            else:
                raise UnsupportedCaller("unsupported awaited future")
            return Choice(condition, _constructor("Ready", _constructor("Ok", result)),
                          _constructor("Ready", _constructor("Err", _value("failure", "Error")))), trace
        if label.startswith("Result::<") and "::map_err::<" in label:
            return args[0], trace
        if label.endswith(" as Try>::branch"):
            value = args[0]
            if value.kind != "constructor" or value.args[0] not in {"Ok", "Err"}:
                raise UnsupportedCaller("unsupported Try input")
            return _constructor("Continue" if value.args[0] == "Ok" else "Break", *value.args[1]), trace
        if " as FromResidual<" in label and label.endswith(">::from_residual"):
            return _constructor("Err", _value("failure", "Error")), trace
        if label == "<WakeupJournalError as Into<DurableWakeupError>>::into":
            return args[0], trace
        raise UnsupportedCaller("unsupported semantic call " + label)

    def execute(self, function, block, state, trace, seen, pending=None):
        if block in seen:
            raise UnsupportedCaller("unsupported caller loop")
        seen = seen + (block,)
        parts = statements(function.blocks[block])
        for statement in parts[:-1]:
            assignment = _split(statement, " = ")
            if len(assignment) != 2:
                raise UnsupportedCaller("unsupported MIR statement " + statement)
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
                    raise UnsupportedCaller("unexpected suspension")
                return self.execute(function, 0, state, trace, (), (pending[0], pending[1], True))
            if pending is not None:
                raise UnsupportedCaller("pending path failed to resume")
            if result.ty == "Bool":
                return result
            if result.kind == "record" and result.ty == "Coroutine":
                return result
            if result.kind == "constructor" and result.args[0] == "Ready":
                result = result.args[1][0]
            if result.kind != "constructor" or result.args[0] not in {"Ok", "Err"}:
                raise UnsupportedCaller("unsupported caller return")
            if result.args[0] == "Err":
                return Value("failure", (trace,))
            return Value("success", (result.args[1][0], trace))
        if terminator == "unreachable":
            return Value("failure")
        if terminator.startswith("goto -> bb"):
            return proceed(int(terminator[10:]))
        if " -> " not in terminator:
            raise UnsupportedCaller("unsupported semantic terminator")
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
            raise UnsupportedCaller("unsupported symbolic switch")
        normal = re.search(r"(?:return|success): bb([0-9]+)", targets)
        if normal is None:
            raise UnsupportedCaller("no normal call destination")
        if operation.startswith("drop("):
            return proceed(int(normal.group(1)))
        assignment = _split(operation, " = ")
        if len(assignment) != 2:
            raise UnsupportedCaller("unsupported call assignment")
        destination, invocation = assignment
        label, operands = _invocation(invocation)
        if pending is not None and label.endswith(" as futures::Future>::poll"):
            if not pending[2]:
                raise UnsupportedCaller("nested poll while validating suspension")
            future = self.dereference(self.expression(operands[0], state), state)
            saved = {key: value for key, value in state.items() if key[0] == "saved"}
            if block != pending[0] or future != pending[1][0] or trace != pending[1][1] or saved != pending[1][2]:
                raise UnsupportedCaller("resumption changes future or semantic actions")
            return Value("resumed")
        result, actions = self.call(label, operands, state, trace)
        if isinstance(result, Choice):
            future = self.dereference(self.expression(operands[0], state), state)
            saved = {key: value for key, value in state.items() if key[0] == "saved"}
            check = (function.name, block, future, actions, tuple(sorted(saved.items())))
            if check not in self.pending_checks:
                pending_state = dict(state)
                self.assign(_place(destination), _constructor("Pending"), pending_state)
                checked = self.execute(function, int(normal.group(1)), pending_state, actions, (),
                                       (block, (future, actions, saved), False))
                if checked != Value("resumed"):
                    raise UnsupportedCaller("unsupported pending/resume path")
                self.pending_checks.add(check)
            yes_state, no_state = dict(state), dict(state)
            self.assign(_place(destination), result.yes, yes_state)
            self.assign(_place(destination), result.no, no_state)
            return _operation("if", result.condition, proceed(int(normal.group(1)), yes_state, actions),
                              proceed(int(normal.group(1)), no_state, actions), ty="Outcome")
        self.assign(_place(destination), result, state)
        return proceed(int(normal.group(1)), actions=actions)

    def set_layout(self, body):
        self.slots = {}
        for variant, fields in re.findall(r"[A-Za-z0-9]+\s*\(([0-9]+)\): \[([^\]]*)\]", body.declarations):
            for offset, field in enumerate(fields.split(", ") if fields else []):
                if not re.fullmatch(r"_s[0-9]+", field):
                    raise UnsupportedCaller("unsupported coroutine saved field")
                self.slots[(int(variant), offset)] = field

    def initial(self, constructor, arguments):
        coroutine = self.execute(constructor, 0, {("local", offset): value for offset, value in enumerate(arguments, 1)}, (), ())
        return {("local", 1): Value("record", ("Pin", (Reference(("coroutine",)),))),
                ("local", 2): _value("context", "Context"), ("coroutine",): coroutine,
                ("discriminant", ("coroutine",)): Value("number", (0,), "Nat")}

    def project(self):
        self.pending_checks.clear()
        body = self.select("::recover::{closure#0}")
        self.set_layout(body)
        if not self.slots:
            raise UnsupportedCaller("missing coroutine storage layout")
        constructor = self.select("::recover")
        store_values = {"event_store": _value("eventStore", "EventStore"), "journal": _value("journal", "Journal"),
                        "command_id": _value("storeCommandId", "Nat")}
        store = Value("record", ("Store", tuple(store_values[field] for field in self.store_fields)), "Store")
        state = self.initial(constructor, [View(store), View(_value("entry", "Entry")), View(_value("scheduleId", "Nat"))])
        return self.execute(body, 0, state, (), ())

    def readonly(self):
        constructor = self.select("::append_stream")
        body = self.select("::append_stream::{closure#0}")
        self.set_layout(body)
        store = Value("record", ("ReadOnlyConfirmed", (_value("eventStore", "EventStore"),)), "ReadOnlyConfirmed")
        self.readonly_mode = True
        try:
            state = self.initial(constructor, [View(store), _value("request", "Request")])
            return self.execute(body, 0, state, (), ())
        finally:
            self.readonly_mode = False


def _lean(value):
    kind, args = value.kind, value.args
    if kind == "atom":
        return args[0]
    if kind == "number":
        return str(args[0])
    if kind == "boolean":
        return str(args[0]).lower()
    if kind == "field":
        return "(" + _lean(args[0]) + ")." + args[1]
    if kind == "equal":
        if args[0].ty == "Prepared":
            return "(sourcePreparedEq " + _lean(args[0]) + " " + _lean(args[1]) + ")"
        return "(" + _lean(args[0]) + " == " + _lean(args[1]) + ")"
    if kind == "not":
        return "(!" + _lean(args[0]) + ")"
    if kind == "isSome":
        return "(" + _lean(args[0]) + ").isSome"
    if kind == "optionAny":
        return "(" + _lean(args[0]) + ").any (fun " + _lean(args[1]) + " => " + _lean(args[2]) + ")"
    if kind == "if":
        return "(if " + _lean(args[0]) + " then\n  " + _lean(args[1]) + "\nelse\n  " + _lean(args[2]) + ")"
    if kind == "constructor" and args[0] == "Some":
        return "(some " + _lean(args[1][0]) + ")"
    if kind == "failure":
        return "(.error ())"
    if kind == "success":
        result, trace = args
        if result.ty != "Response":
            raise UnsupportedCaller("unsupported successful response")
        position = result.args[1][0] if result.kind == "record" else _operation("field", result, "position", ty="Nat")
        return "(.ok { position := " + _lean(position) + ", actions := [" + ", ".join(_lean(action) for action in trace) + "] })"
    if kind == "recoverAction":
        readonly, stream, guard, events = args
        return "(.recover " + str(readonly).lower() + " " + _lean(stream) + " " + _lean(guard) + " " + _lean(events) + ")"
    if kind == "confirmAction":
        return "(.confirm " + _lean(args[0]) + " " + _lean(args[1]) + ")"
    raise UnsupportedCaller("unsupported emitted caller value " + kind)


CALLER_TYPES = """
inductive CallerAction where
  | recover (readOnly : Bool) (scheduleId : Nat) (guard : Guard) (events : List Event)
  | confirm (entry : Entry) (position : Nat)
  deriving DecidableEq

structure CallerSuccess where
  position : Nat
  actions : List CallerAction
  deriving DecidableEq
"""


def render_caller(text, record_crate, inspect_crate):
    caller = Caller(text, record_crate, inspect_crate)
    recovery = caller.project()
    readonly = caller.readonly()
    if readonly.kind != "failure" or len(readonly.args) != 1:
        raise UnsupportedCaller("read-only append has unsupported effects or successful return")
    effects = len(readonly.args[0])
    return CALLER_TYPES + """
def readOnlyAppendResult : Except Unit Nat :=
  """ + _lean(readonly) + """

def readOnlyUnderlyingAppendCalls : Nat := """ + str(effects) + """

def recoverCaller (storeCommandId scheduleId : Nat) (entry : Entry) (recovered : Nat)
    (recoveryOk confirmOk : Bool) (confirmed : Entry) : Except Unit CallerSuccess :=
  """ + _lean(recovery) + "\n"


def caller_contracts(text, record_crate, inspect_crate):
    caller = Caller(text, record_crate, inspect_crate)
    caller.project()
    caller.readonly()
    return sorted(caller.contracts)
