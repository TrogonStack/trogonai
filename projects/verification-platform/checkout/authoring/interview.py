"""Interview an owner, export native Atlas documents and review scoped assumptions."""

import argparse
import json
import sqlite3
import subprocess
import sys
import time
from contextlib import closing
from html import escape
from pathlib import Path

from .atlas import inspect, manifest
from .decisions import review
from .model import generate, label, load_profile, require, unique


def page(profile, queue, native):
    def tag(kind, value):
        return f'<span class="{kind}">{escape(value)}</span>'

    lines = []
    for source, command, event, state in profile["transitions"]:
        lines.append(
            "<li>"
            + " → ".join(
                [tag("state", source), tag("command", command), tag("event", event), tag("state", state)]
            )
            + "</li>"
        )
    cases = []
    for case in generate(profile)["scenarios"]:
        held = "Review" if case["id"] in queue["held"] else "Recheck"
        values = [
            case["id"],
            ", ".join(case["given"]) or "Empty stream",
            case["when"],
            case["then"] or "Refuse",
            case["state"],
            held,
        ]
        cases.append("<tr>" + "".join(f"<td>{escape(text)}</td>" for text in values) + "</tr>")
    questions = []
    for issue in queue["issues"]:
        state = f"{issue['status']} · {issue['role']}"
        text = issue["question"]
        if "answer" in issue:
            text += f" {issue['answer']} ({issue['rationale']})"
        if "findings" in issue:
            text += f" {issue['rationale']}"
        questions.append(f"<li>{escape(text)} <small>{escape(state)}</small></li>")
    scope = "Native Atlas decoding checked" if native else "Native decoding pending"
    return f"""<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{escape(profile["title"])}</title>
<style>
body{{font:16px/1.5 system-ui;color:#1a2931;background:#f8f6ef;margin:3vw auto;padding:2vw;max-width:65rem}}
h1,h2{{font-family:Georgia,serif}}h1{{font-size:2.25rem}}.flow{{list-style:none;padding:0}}
li{{margin:.75rem 0}}span,small{{display:inline-block;border-radius:4px;padding:.35rem .7rem}}
.command{{background:#98d6ed}}.event{{background:#ffc175}}.state{{background:#b7e2cb}}
small{{color:#793309;background:#fff0dd}}section{{overflow:auto}}table{{border-collapse:collapse;width:100%}}
td,th{{padding:.5rem;text-align:left;border-bottom:1px solid #cec9b8}}th{{background:#e9e6dc}}
</style>
<h1>{escape(profile["title"])}</h1><p>{escape(profile["description"])}</p>
<p>Provisional model · {scope} · No Atlas approval</p>
<h2>Event flow</h2><p>State → command → event → state</p><ul class="flow">{"".join(lines)}</ul>
<h2>Assumptions</h2><ul>{"".join("<li>" + escape(a) + "</li>" for a in profile["assumptions"])}</ul>
<h2>Decisions</h2><ul>{"".join(questions)}</ul>
<h2>Scenarios</h2><section><table><thead><tr><th>Scenario</th><th>Given</th><th>When</th>
<th>Then</th><th>State</th><th>Next</th></tr></thead><tbody>{"".join(cases)}</tbody></table></section>
<p>Review snapshot only. Repeat the interview report after a policy or source change.</p></html>
"""


def parse(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", type=Path, help="Explicit model to propose at start")
    parser.add_argument("--journal", type=Path, required=True, help="Private SQLite file for this interview")
    parser.add_argument("--trust", type=Path, help="Independently trusted role public keys")
    parser.add_argument("--findings", type=Path, help="Trusted local findings for missing-proof opt-outs")
    commands = parser.add_subparsers(dest="command", required=True)
    interview = commands.add_parser("start", help="Draft from a supported profile and preserve the request")
    interview.add_argument("description", nargs="?")
    interview.add_argument("--ask", action="store_true", help="Collect provisional replies in the terminal")
    export = commands.add_parser("export")
    export.add_argument("output", type=Path)
    export.add_argument("--inspector", type=Path)
    commands.add_parser("queue")
    flag = commands.add_parser("flag")
    flag.add_argument("scenario")
    flag.add_argument("question")
    flag.add_argument("--role", choices=("domain", "administrator"), default="domain")
    for name in ("answer", "approve", "opt-out"):
        action = commands.add_parser(name, help="Print signing bytes or apply a detached signature")
        action.add_argument("scenario" if name == "opt-out" else "id")
        action.add_argument("--signature", type=Path)
        if name == "answer":
            action.add_argument("--answer", required=True)
        if name != "approve":
            action.add_argument("--rationale", required=True)
            action.add_argument("--until", type=int, required=True, help="Exclusive Unix expiry")
    return parser.parse_args(argv)


def start(journal, profile, notes):
    manifest(profile)
    transcript = {"description": profile["description"], "notes": notes}
    with closing(sqlite3.connect(journal)) as db, db:
        db.execute(
            "CREATE TABLE IF NOT EXISTS interview "
            "(id INTEGER PRIMARY KEY CHECK(id=1), draft TEXT, profile TEXT)"
        )
        db.execute("INSERT INTO interview VALUES (1, ?, ?)", (json.dumps(transcript), json.dumps(profile)))


def resume(journal):
    require(journal.is_file(), "Start the interview before loading this journal")
    with closing(sqlite3.connect(journal)) as db:
        row = db.execute("SELECT draft, profile FROM interview WHERE id=1").fetchone()
    require(row, "Interview is incomplete")
    return tuple(json.loads(raw, object_pairs_hook=unique) for raw in row)


def export(output, profile, report, inspector):
    output.mkdir(parents=True, mode=0o700, exist_ok=False)
    proposal = output / "model.yaml"
    proposal.write_bytes(manifest(profile))
    if inspector:
        owner = inspect(profile, proposal, inspector.resolve())
        (output / "native.json").write_text(json.dumps(owner, indent=2))
    for name, value in (("model", generate(profile)), ("review", report)):
        (output / (name + ".json")).write_text(json.dumps(value, indent=2) + "\n")
    (output / "index.html").write_text(page(profile, report, inspector is not None))


def main(argv=None):
    args = parse(argv)
    request = None
    signature = None
    if args.command == "start":
        statement = args.description or input("What workflow should the model describe? ")
        require(label(statement), "Enter a one-line workflow description")
        profile = load_profile(args.profile) if args.profile else load_profile()
        require(
            args.profile or statement.casefold() == profile["description"].casefold(),
            "Unknown request. Supply an explicit --profile or propose a model through MCP",
        )
        profile["description"] = statement
        generate(profile)
        notes = {}
        if args.ask:
            for name, role, _, question in profile["questions"]:
                reply = input(f"{role} · {question} [Enter for unknown] ").strip()
                require(not reply or label(reply), "Invalid response")
                notes[name] = reply or "we don't know"
        start(args.journal, profile, notes)
    transcript, profile = resume(args.journal)
    if args.profile:
        require(
            profile == dict(load_profile(args.profile), description=profile["description"]),
            "Changed profile. Start a new interview and reverify all decisions",
        )
    if args.command == "flag":
        request = {"action": "flag", "question": args.question, "scenario": args.scenario, "role": args.role}
    elif args.command in ("answer", "approve", "opt-out"):
        request = {"action": args.command}
        if args.command == "opt-out":
            request.update(scenario=args.scenario)
        else:
            request.update(id=args.id)
        if args.command == "answer":
            request.update(answer=args.answer)
        if args.command != "approve":
            request.update(rationale=args.rationale, until=args.until)
        if args.signature:
            signature = args.signature.read_bytes()
    report = review(
        args.journal,
        profile,
        int(time.time()),
        trust=args.trust,
        action=request,
        signature=signature,
        findings=load_profile(args.findings) if args.findings else None,
    )
    if isinstance(report, bytes):
        sys.stdout.buffer.write(report)
        return
    report["transcript"] = transcript
    report["assumptions"] = profile["assumptions"]
    if args.command == "export":
        export(args.output, profile, report, args.inspector)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, TypeError, sqlite3.Error, subprocess.SubprocessError) as error:
        raise SystemExit(f"Interview refused. {error}") from None
