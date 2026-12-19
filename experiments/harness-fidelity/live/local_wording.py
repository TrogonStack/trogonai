"""Generate private tool wording from verified local source trees. Never publish the output."""

import argparse
import ast
import hashlib
import json
import os
import re
from pathlib import Path

# FreeHand 67a9683 and Pi 7cf495d from cases/inventory.json. Check bytes before reading
# any location, including the definitions used in Pi's template literals.
AGENT = "src/freehand/runtime/agent.py"
TOOLS = "packages/coding-agent/src/core/tools/"
DIGESTS = {
    AGENT: "4d2c914a3b766ca93266ab8958374995191f130273bfcdeb64ebfdf9f3be73e9",
    f"{TOOLS}read.ts": "d590d463083fb909aa3d20134825b3455b6d92a447ed1e8fa20ccebc5695a778",
    f"{TOOLS}bash.ts": "71709ee87db2ad4ac75ef8d649c8ccbb841c13a233dd318ef69ed6645ad3cea7",
    f"{TOOLS}edit.ts": "8c40365f7c50b60ba27084f028ae7734b5ddba18a91b8aa29d939ed6d2aad7f2",
    f"{TOOLS}write.ts": "b93b6a83eaee6959ae713934bbcdba834a39b023694a3ca986c73b331f771a3d",
    f"{TOOLS}truncate.ts": "56cd5c5e493bb6ebfbfd75d81fac150ea58e72c43b5f5205f0c474c2bce85bb7",
}

# Locations of the tool description and input descriptions. Output schemas
# also contain description literals and must never appear on the input.
PI_LINES = {
    "read": (239, {"path": 15, "offset": 16, "limit": 17}),
    "bash": (295, {"command": 41, "timeout": 42}),
    "edit": (
        146,
        {
            "path": 31,
            "edits": 33,
            "edits/items/properties/oldText": 21,
            "edits/items/properties/newText": 24,
        },
    ),
    "write": (51, {"path": 11, "content": 12}),
}


def python_description(source, line, user):
    """Read a dictionary value without executing the module or any expressions."""
    for node in ast.walk(ast.parse(source)):
        if not isinstance(node, ast.Dict):
            continue
        for key, value in zip(node.keys, node.values, strict=True):
            if not (
                isinstance(key, ast.Constant)
                and key.lineno == line
                and key.value == "description"
            ):
                continue
            parts = value.values if isinstance(value, ast.JoinedStr) else [value]
            text = []
            for part in parts:
                if isinstance(part, ast.Constant) and isinstance(part.value, str):
                    text.append(part.value)
                elif (
                    isinstance(part, ast.FormattedValue)
                    and isinstance(part.value, ast.Name)
                    and part.value.id == "user"
                    and part.conversion == -1
                    and part.format_spec is None
                ):
                    text.append(user)
                else:
                    raise ValueError("unsupported FreeHand description expression")
            return "".join(text)
    raise ValueError(f"missing FreeHand description at line {line}")


def ts_description(source, line):
    """Accept the pinned string forms and only the Unix Bash defaults."""
    lines = source.splitlines()
    field = lines[line - 1]
    if field.rstrip().endswith("description:"):
        field += "\n" + lines[line]
    match = re.search(
        r'\bdescription:\s*("(?:[^"\\\n]|\\.)*"|`[^`\\\n]*`)\s*[,}]', field
    )
    if not match:
        raise ValueError(f"expected a Pi literal at line {line}")
    literal = match[1]
    if literal.startswith('"'):
        return json.loads(literal)
    # bash.ts:481, truncate.ts:11-12 in the verified files.
    text = literal[1:-1].replace("${config.shellName}", "bash")
    text = text.replace("${DEFAULT_MAX_LINES}", "2000")
    text = text.replace("${DEFAULT_MAX_BYTES / 1024}", "50")
    if "${" in text:
        raise ValueError("unsupported Pi description expression")
    return text


def rust_string(text):
    escapes = {'"': '\\"', "\\": "\\\\", "\n": "\\n", "\r": "\\r", "\t": "\\t"}
    parts = []
    for char in text:
        if char in escapes:
            parts.append(escapes[char])
        elif char.isprintable():
            parts.append(char)
        else:
            parts.append(f"\\u{{{ord(char):x}}}")
    return '"' + "".join(parts) + '"'


def function(name, description, parameters):
    entries = "".join(
        f'            ("/properties/{path}", {rust_string(text)}),\n'
        for path, text in parameters.items()
    )
    return (
        f"pub(super) fn {name}() -> crate::ToolWording<'static> {{\n"
        "    crate::ToolWording {\n"
        f"        description: Some({rust_string(description)}),\n"
        "        parameters: &[\n"
        f"{entries}"
        "        ],\n"
        "    }\n"
        "}\n"
    )


def generate(freehand, pi, user, output):
    if output.is_symlink() or (
        output.exists() and (not output.is_dir() or any(output.iterdir()))
    ):
        raise ValueError("choose a new or empty private output directory")
    sources = {}
    for name, expected in DIGESTS.items():
        data = ((freehand if name == AGENT else pi) / name).read_bytes()
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError(f"source digest mismatch for {name}")
        sources[name] = data.decode("utf-8")

    agent = sources[AGENT]
    bash = function(
        "bash",
        python_description(agent, 303, user),
        {
            "timeout_s": python_description(agent, 312, user),
            "description": python_description(agent, 279, user),
        },
    )
    tools = []
    for name, (line, fields) in PI_LINES.items():
        source = sources[TOOLS + name + ".ts"]
        tools.append(
            function(
                name,
                ts_description(source, line),
                {path: ts_description(source, loc) for path, loc in fields.items()},
            )
        )

    output.mkdir(mode=0o700, exist_ok=True)
    for filename, text in (("freehand.rs", bash), ("pi.rs", "\n".join(tools))):
        fd = os.open(output / filename, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as target:
            target.write(text)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--freehand", type=Path, required=True)
    parser.add_argument("--pi", type=Path, required=True)
    parser.add_argument("--user", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    generate(args.freehand, args.pi, args.user, args.output)
