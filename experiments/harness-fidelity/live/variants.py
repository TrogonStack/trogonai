"""Exercise multiple inputs on a single restored workspace."""

import json

RESUMES = {"fh.opening.first-user-once", "pi.session.print-continue"}
CONTINUE_TASK = "Continue the fixture task using the previous answer."
COMPLETION = {"type": "message", "text": "Synthetic completion."}


def call(name, **arguments):
    return {"type": "function_call", "name": name, "arguments": arguments}


def edit(old, new):
    return {"oldText": old, "newText": new}


def expand(case, script):
    if case in RESUMES:
        return [*script, {"type": "message", "text": "Synthetic continuation."}]
    if case == "fh.bash.timeout.range":
        variants = [
            call("bash", command="printf t", description="Print t", timeout_s=value)
            for value in (1, 120, 86400, "30", 30.9, 0, 86401, "1.5", "1e2", "+3")
        ]
    elif case == "pi.bash.render":
        variants = [call("bash", command="true"), call("bash", command="exit 7")]
    elif case == "pi.read.errors-images-empty":
        variants = [
            call("read", path="empty.txt"),
            call("read", path="wide-line.txt"),
            call("read", path="long.txt", offset=99999),
        ]
    elif case == "pi.edit.atomic-and-fuzzy":
        variants = [
            call(
                "edit",
                path="notes.txt",
                edits=[edit("alpha", "A"), edit("alpha\nbeta", "B")],
            ),
            call(
                "edit",
                path="fuzzy.txt",
                edits=[
                    edit("alpha trailing", "trimmed"),
                    edit('"quote"', "quoted"),
                    edit("line-dash", "dash"),
                    edit("file", "expanded"),
                ],
            ),
        ]
    elif case == "pi.edit.edits-array":
        variants = [
            call("edit", path="notes.txt", edits=json.dumps([edit("beta", "BETA")])),
            call("edit", path="notes.txt", edits=edit("ALPHA", "first")),
            call("edit", path="notes.txt", **edit("GAMMA", "last")),
        ]
    else:
        return script
    return [*script[:-1], *variants, script[-1]]
