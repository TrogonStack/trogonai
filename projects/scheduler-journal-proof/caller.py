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


def functions(text):
    masked = _masked(text)
    result = []
    for match in re.finditer(r"^fn (.+?)\(", masked, re.MULTILINE):
        line_end = masked.find("\n", match.start())
        header = masked[match.start():line_end]
        if not header.rstrip().endswith("{"):
            raise UnsupportedCaller("unsupported function header")
        start = masked.rfind("{", match.start(), line_end)
        end = _closing(masked, start)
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
        fn = Function(text[match.start(1):match.end(1)], blocks)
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


def _successors(body):
    statements = [part.strip() for part in _masked(body).split(";") if part.strip()]
    if not statements:
        raise UnsupportedCaller("missing terminator")
    term = statements[-1]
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
