"""A language server just real enough to test the client against.

It speaks the base protocol over stdio, offers pull diagnostics, and reports
one error on every line containing BAD. For navigation it reads every `.rs`
file under its root: a definition is the line `fn <word>`, references are every
whole-word use, and hover names the word. Each start appends a line to the file
named by its first argument, so a test can count how often it was started.
"""

import json
import os
import re
import sys

if len(sys.argv) > 1:
    with open(sys.argv[1], "a", encoding="utf-8") as log:
        log.write("start\n")

documents = {}
root = None


def read_message():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        name, _, value = line.decode("ascii").partition(":")
        if name.strip().lower() == "content-length":
            length = int(value.strip())
    if length is None:
        return None
    return json.loads(sys.stdin.buffer.read(length))


def send(message):
    body = json.dumps(message).encode("utf-8")
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()


def diagnose(text):
    return [
        {
            "range": {"start": {"line": n, "character": 0}, "end": {"line": n, "character": 3}},
            "severity": 1,
            "source": "fake",
            "message": "bad thing",
        }
        for n, line in enumerate(text.split("\n"))
        if "BAD" in line
    ]


def uri_of(path):
    return "file://" + path


def path_of(uri):
    return uri[len("file://"):]


def sources():
    """Every .rs file under the root, with open documents' text taking precedence."""
    found = {}
    for directory, _, names in os.walk(root or "."):
        for name in sorted(names):
            if name.endswith(".rs"):
                path = os.path.join(directory, name)
                with open(path, encoding="utf-8") as handle:
                    found[uri_of(path)] = handle.read()
    found.update(documents)
    return found


def word_at(params):
    uri = params["textDocument"]["uri"]
    text = sources().get(uri, "")
    lines = text.split("\n")
    position = params["position"]
    line = lines[position["line"]] if position["line"] < len(lines) else ""
    for match in re.finditer(r"\w+", line):
        if match.start() <= position["character"] <= match.end():
            return match.group(0)
    return None


def occurrences(word, pattern):
    places = []
    for uri, text in sorted(sources().items()):
        for n, line in enumerate(text.split("\n")):
            for match in re.finditer(pattern, line):
                start = match.start(1)
                places.append({"uri": uri, "range": {
                    "start": {"line": n, "character": start},
                    "end": {"line": n, "character": start + len(word)}}})
    return places


while True:
    message = read_message()
    if message is None:
        break
    method = message.get("method")
    params = message.get("params") or {}
    if method == "initialize":
        root = path_of(params.get("rootUri") or "file://.")
        send({"jsonrpc": "2.0", "id": message["id"], "result": {"capabilities": {
            "textDocumentSync": 1,
            "diagnosticProvider": {"interFileDependencies": False, "workspaceDiagnostics": False},
            "definitionProvider": True,
            "referencesProvider": True,
            "hoverProvider": True,
        }}})
    elif method == "textDocument/definition":
        word = word_at(params)
        found = occurrences(word, r"\bfn (" + re.escape(word) + r")\b") if word else []
        send({"jsonrpc": "2.0", "id": message["id"], "result": found})
    elif method == "textDocument/references":
        word = word_at(params)
        found = occurrences(word, r"\b(" + re.escape(word) + r")\b") if word else []
        send({"jsonrpc": "2.0", "id": message["id"], "result": found})
    elif method == "textDocument/hover":
        word = word_at(params)
        result = {"contents": {"kind": "markdown", "value": "```fake\nfn " + word + "\n```"}} \
            if word else None
        send({"jsonrpc": "2.0", "id": message["id"], "result": result})
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        document = params["textDocument"]
        text = document.get("text")
        if text is None:
            text = params["contentChanges"][-1]["text"]
        documents[document["uri"]] = text
    elif method == "textDocument/diagnostic":
        text = documents.get(params["textDocument"]["uri"], "")
        send({"jsonrpc": "2.0", "id": message["id"],
              "result": {"kind": "full", "items": diagnose(text)}})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": message["id"], "result": None})
    elif method == "exit":
        break
    elif "id" in message:
        send({"jsonrpc": "2.0", "id": message["id"], "result": None})
