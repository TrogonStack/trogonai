"""Static determinism lint for durable function bodies.

Finds workflow bodies with the SDK's own idioms (generator functions whose
first parameter is a ``Context``, and functions passed to ``Worker.register``)
and reports direct nondeterministic calls with the ``ctx`` replacement::

    python -m durable_nats_sdk.lint src/
    python -m durable_nats_sdk.lint --strict src/

Opt out per function with ``# durable-nats: allow-nondeterminism`` on the
``def`` line. Findings never fail the run unless ``--strict`` is given.
"""

from __future__ import annotations

import argparse
import ast
import io
import sys
import tokenize
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, Sequence

OPT_OUT_MARKER = "durable-nats: allow-nondeterminism"

_NOW = "yield ctx.now()"
_RANDOM = "yield ctx.random()"
_UUID = "yield ctx.uuid()"
_SLEEP = "yield ctx.sleep(seconds)"
_STEP = "move it into a function and call it with yield ctx.step(fn)"
_RETRY_ATTEMPT = (
    "worker-local retry counter",
    "do not branch on it; read it only for telemetry with an opt-out comment",
)

_EXACT: dict[str, tuple[str, str]] = {
    "time.time": ("wall clock", _NOW),
    "time.time_ns": ("wall clock", _NOW),
    "time.monotonic": ("monotonic clock", _NOW),
    "time.monotonic_ns": ("monotonic clock", _NOW),
    "time.perf_counter": ("monotonic clock", _NOW),
    "time.perf_counter_ns": ("monotonic clock", _NOW),
    "time.sleep": ("sleep outside ctx", _SLEEP),
    "asyncio.sleep": ("sleep outside ctx", _SLEEP),
    "datetime.datetime.now": ("wall clock", _NOW),
    "datetime.datetime.utcnow": ("wall clock", _NOW),
    "datetime.datetime.today": ("wall clock", _NOW),
    "datetime.date.today": ("wall clock", _NOW),
    "uuid.uuid1": ("uuid generation", _UUID),
    "uuid.uuid4": ("uuid generation", _UUID),
    "os.getenv": ("environment variable", _STEP),
    "os.environ": ("environment variable", _STEP),
    "open": ("filesystem access", _STEP),
    "io.open": ("filesystem access", _STEP),
}

_PREFIXES: dict[str, tuple[str, str]] = {
    "random": ("random number", _RANDOM),
    "requests": ("network call", _STEP),
    "httpx": ("network call", _STEP),
    "urllib": ("network call", _STEP),
}


@dataclass(frozen=True)
class Finding:
    """One nondeterministic call inside a workflow body. ``col`` is 1-based."""

    path: str
    line: int
    col: int
    function: str
    call: str
    kind: str
    replacement: str

    def __str__(self) -> str:
        return (
            f"{self.path}:{self.line}:{self.col}: {self.call} in workflow "
            f"{self.function!r} is nondeterministic ({self.kind}); use {self.replacement}"
        )


def _dotted(node: ast.expr) -> str | None:
    parts: list[str] = []
    while isinstance(node, ast.Attribute):
        parts.append(node.attr)
        node = node.value
    if isinstance(node, ast.Name):
        parts.append(node.id)
        return ".".join(reversed(parts))
    return None


def _import_aliases(tree: ast.AST) -> dict[str, str]:
    aliases: dict[str, str] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.asname:
                    aliases[alias.asname] = alias.name
                else:
                    root = alias.name.split(".")[0]
                    aliases[root] = root
        elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
            for alias in node.names:
                aliases[alias.asname or alias.name] = f"{node.module}.{alias.name}"
    return aliases


def _canonical(node: ast.expr, aliases: dict[str, str]) -> str | None:
    name = _dotted(node)
    if name is None:
        return None
    head, _, rest = name.partition(".")
    resolved = aliases.get(head, head)
    return f"{resolved}.{rest}" if rest else resolved


def _classify(name: str) -> tuple[str, str] | None:
    if name.rsplit(".", 1)[-1] == "retry_attempt":
        return _RETRY_ATTEMPT
    if name in _EXACT:
        return _EXACT[name]
    root = name.split(".")[0]
    if root in _PREFIXES and "." in name:
        return _PREFIXES[root]
    return None


def _is_context_annotation(annotation: ast.expr | None) -> bool:
    if annotation is None:
        return False
    if isinstance(annotation, ast.Constant) and isinstance(annotation.value, str):
        return annotation.value.split(".")[-1].strip() == "Context"
    name = _dotted(annotation)
    return name is not None and name.split(".")[-1] == "Context"


def _own_nodes(func: ast.FunctionDef | ast.AsyncFunctionDef) -> Iterable[ast.AST]:
    stack: list[ast.AST] = list(reversed(func.body))
    while stack:
        node = stack.pop()
        yield node
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.ClassDef)):
            continue
        stack.extend(reversed(list(ast.iter_child_nodes(node))))


def _is_generator(func: ast.FunctionDef | ast.AsyncFunctionDef) -> bool:
    return any(isinstance(n, (ast.Yield, ast.YieldFrom)) for n in _own_nodes(func))


def _first_param(func: ast.FunctionDef | ast.AsyncFunctionDef) -> ast.arg | None:
    params = [*func.args.posonlyargs, *func.args.args]
    return params[0] if params else None


def _is_context_generator(func: ast.FunctionDef | ast.AsyncFunctionDef) -> bool:
    first = _first_param(func)
    if first is None or not _is_generator(func):
        return False
    return _is_context_annotation(first.annotation) or first.arg == "ctx"


def _registered_names(tree: ast.AST) -> set[str]:
    names: set[str] = set()
    for node in ast.walk(tree):
        if not (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "register"):
            continue
        candidates = node.args[1:2] + [kw.value for kw in node.keywords if kw.arg == "fn"]
        names.update(c.id for c in candidates if isinstance(c, ast.Name))
    return names


def _opted_out_lines(source: str) -> set[int]:
    lines: set[int] = set()
    try:
        for tok in tokenize.generate_tokens(io.StringIO(source).readline):
            if tok.type == tokenize.COMMENT and OPT_OUT_MARKER in tok.string:
                lines.add(tok.start[0])
    except (tokenize.TokenError, IndentationError):
        pass
    return lines


def _signature_lines(func: ast.FunctionDef | ast.AsyncFunctionDef) -> range:
    ends = [func.lineno]
    nodes: list[ast.AST] = [*func.args.posonlyargs, *func.args.args, *func.args.kwonlyargs]
    nodes += [n for n in (func.args.vararg, func.args.kwarg, func.returns) if n is not None]
    nodes += [*func.args.defaults, *[d for d in func.args.kw_defaults if d is not None]]
    ends += [n.end_lineno for n in nodes if n.end_lineno is not None]
    return range(func.lineno, max(ends) + 1)


def lint_source(source: str, path: str = "<string>") -> list[Finding]:
    """Lint Python source text; raises ``SyntaxError`` when it does not parse."""
    tree = ast.parse(source, filename=path)
    aliases = _import_aliases(tree)
    registered = _registered_names(tree)
    opted_out = _opted_out_lines(source)
    findings: list[Finding] = []

    for node in ast.walk(tree):
        if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        if not (_is_context_generator(node) or node.name in registered):
            continue
        if opted_out.intersection(_signature_lines(node)):
            continue
        for inner in _own_nodes(node):
            target = inner.func if isinstance(inner, ast.Call) else inner if isinstance(inner, ast.Attribute) else None
            if target is None:
                continue
            name = _canonical(target, aliases)
            if name is None:
                continue
            is_retry_attempt = name.rsplit(".", 1)[-1] == "retry_attempt"
            if isinstance(inner, ast.Attribute) and name != "os.environ" and not is_retry_attempt:
                continue
            hit = _classify(name)
            if hit is None:
                continue
            findings.append(
                Finding(path, target.lineno, target.col_offset + 1, node.name, name, hit[0], hit[1])
            )
    findings.sort(key=lambda f: (f.line, f.col))
    return findings


def _iter_files(paths: Sequence[str | Path]) -> Iterable[Path]:
    for raw in paths:
        p = Path(raw)
        if p.is_dir():
            yield from sorted(p.rglob("*.py"))
        else:
            yield p


def lint_paths(paths: Sequence[str | Path]) -> tuple[list[Finding], list[str]]:
    """Lint files and directories; returns findings and per-file read or parse errors."""
    findings: list[Finding] = []
    errors: list[str] = []
    for file in _iter_files(paths):
        try:
            findings.extend(lint_source(file.read_text(encoding="utf-8"), str(file)))
        except (OSError, UnicodeDecodeError, SyntaxError) as err:
            errors.append(f"{file}: {err}")
    return findings, errors


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m durable_nats_sdk.lint",
        description="Report nondeterministic calls inside durable function bodies.",
    )
    parser.add_argument("paths", nargs="+", help="files or directories to lint")
    parser.add_argument("--strict", action="store_true", help="exit non-zero when anything is reported")
    args = parser.parse_args(argv)

    findings, errors = lint_paths(args.paths)
    for finding in findings:
        print(finding)
    for error in errors:
        print(error, file=sys.stderr)
    return 1 if args.strict and (findings or errors) else 0


if __name__ == "__main__":
    raise SystemExit(main())
