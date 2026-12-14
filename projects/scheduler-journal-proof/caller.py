"""Read the pinned compiler's recovery-caller control flow."""

from dataclasses import dataclass
import re


class UnsupportedCaller(ValueError):
    pass


@dataclass(frozen=True)
class Function:
    name: str
    blocks: dict[int, str]

    def successors(self, block):
        return _successors(self.blocks[block])


def functions(text, include=None):
    masked = _masked(text)
    result = []
    for match in re.finditer(r"^fn (.+?)\(", masked, re.MULTILINE):
        line_end = masked.find("\n", match.start())
        header = masked[match.start():line_end]
        if not header.rstrip().endswith("{"):
            raise UnsupportedCaller("unsupported function header")
        start = masked.rfind("{", match.start(), line_end)
        end = _closing(masked, start)
        function_name = text[match.start(1):match.end(1)]
        if include is not None and not include(function_name):
            continue
        body = text[start + 1:end]
        body_masked = masked[start + 1:end]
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
        fn = Function(function_name, blocks)
        for block in blocks:
            for target in fn.successors(block):
                if target not in blocks:
                    raise UnsupportedCaller("missing control-flow target")
        result.append(fn)
    if not result:
        raise UnsupportedCaller("no caller functions")
    return tuple(result)


def _masked(text):
    token = re.compile(r'//[^\n]*|/\*.*?\*/|b?"(?:\\.|[^"\\])*"|b?\'(?:\\u\{[0-9a-fA-F_]+\}|\\.|[^\'\\\n])\'', re.DOTALL)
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
