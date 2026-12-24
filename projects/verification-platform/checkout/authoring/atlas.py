"""Export a provisional Atlas manifest, then compare the owner's decoded scenarios."""

import hashlib
import json
import subprocess
from pathlib import Path

from .model import generate, load_profile, require, slug, unique

ANNOTATION = "type.googleapis.com/trogonatlas.annotation.v1alpha1."
OWNER = "1b65d3f694d4d68b4152a72921da60752d1e6aed"


def identity(profile, name):
    return {"namespace": profile["namespace"], "slug": name, "version": "1"}


def entities(profile):
    model = generate(profile)
    stream = profile["stream"]
    checkout = {
        **profile,
        "description": load_profile()["description"],
    } == load_profile()
    persona, screen = (
        ("shopper", "checkout-page") if checkout else ("initiator", "entry")
    )
    key = stream.replace("-", "_")
    documents, members = [], []

    def add(kind, name, title, **spec):
        metadata = {"name": name, "namespace": profile["namespace"], "version": 1}
        documents.append(
            {
                "apiVersion": "eventmodel.atlas.trogonstack.com/v1alpha1",
                "kind": kind,
                "metadata": metadata,
                "spec": dict(title=title, **spec),
            }
        )
        members.append(
            {"kind": "ENTITY_KIND_" + slug(kind).upper().replace("-", "_"), "id": name}
        )

    def ref(name):
        return {"id": identity(profile, name)}

    def schema(*fields):
        return {
            "@type": "type.googleapis.com/trogonatlas.schema.v1alpha1.Schema",
            "fields": fields,
        }

    def question(text, role):
        return {
            "@type": ANNOTATION + "OpenQuestionAnnotation",
            "question": text,
            "owner": role,
        }

    state = {"name": "state", "type": {"enumeration": {"values": model["states"]}}}
    order = {"name": key, "type": {"string": {}}}
    transitions = []
    for event in model["events"]:
        targets = {
            dst for _, _, emitted, dst in profile["transitions"] if emitted == event
        }
        successors = sorted(
            {e for src, _, e, _ in profile["transitions"] if src in targets}
        )
        if successors:
            transitions.append(
                {
                    "after": ref(slug(event)),
                    "next": [{"event": ref(slug(e))} for e in successors],
                }
            )
    add(
        "Swimlane",
        stream,
        profile["title"],
        order=1,
        streamId="{" + key + "}",
        state=[state],
        transitions=transitions,
    )
    add("Persona", persona, persona.title(), role=persona)
    add("Ui", screen, profile["title"])
    events = [slug(event) for event in model["events"]]
    for event in model["events"]:
        add(
            "Event",
            slug(event),
            event,
            swimlane=ref(stream),
            schema=schema(order),
            doc=f"The stream key supplies {key}.",
        )
    add(
        "ReadModel",
        "status",
        profile["title"] + " status",
        key=[key],
        schema=schema(order, state),
        sourceEvents=[ref(event) for event in events],
    )
    for event in events:
        add(
            "ReadModelSlice",
            "show-" + event,
            "Project " + event,
            projectionRole="PROJECTION_ROLE_UPSERT",
            readModel="status",
            sourceEvents=[event],
        )

    for command in model["commands"]:
        name = slug(command)
        add("Command", name, command, swimlane=ref(stream), schema=schema(order))
        scenarios = []
        for row in model["scenarios"]:
            if row["when"] != command:
                continue
            case = {
                "id": row["id"],
                "title": row["id"].replace("-", " "),
                "given": [slug(v) for v in row["given"]],
                "when": name,
                "doc": "Resulting state is " + row["state"],
            }
            if row["then"] is None:
                case["reject"] = {
                    "reasonCode": "REFUSED",
                    "doc": "Command refused in this state.",
                }
            else:
                case["emit"] = {"events": [slug(row["then"])]}
            scenarios.append(case)
        produces = sorted(
            {slug(e) for _, c, e, _ in profile["transitions"] if c == command}
        )
        actor = (
            {"persona": persona, "ui": screen}
            if command == model["commands"][0]
            else {}
        )
        add(
            "CommandSlice",
            name + "-slice",
            command,
            command=name,
            emittedEvents=produces,
            scenarios=scenarios,
            metadata=[
                question(q, role)
                for _, role, scope, q in profile["questions"]
                if command in scope
            ],
            **actor,
        )
    if checkout:
        add(
            "Processor",
            "capture-manager",
            "Capture manager",
            docTrigger="Signed capture confirmation matches the authorized attempt.",
        )
        add(
            "AutomationSlice",
            "capture-policy",
            "Record confirmed capture after authorization",
            processor="capture-manager",
            sourceReadModels=["status"],
            emittedCommand="capture",
            scenarios=[
                {
                    "id": "authorized",
                    "given": ["status"],
                    "whenDoc": "State is Authorized and a correlated provider capture confirmation has been verified",
                    "then": "capture",
                },
                {
                    "id": "uncertain",
                    "given": ["status"],
                    "whenDoc": "State is Uncertain",
                    "noCommand": {"doc": "Wait for a definitive provider outcome."},
                },
            ],
        )
    for name, path in paths(profile, checkout).items():
        add(
            "Storyboard",
            "flow-" + name,
            name.replace("-", " "),
            entry={"human": {"persona": persona, "ui": screen}, "readModel": "status"},
            slices=path["slices"],
            outcome={"events": [path["last"]]},
        )
    add(
        "EventModel",
        "payment" if checkout else "workflow",
        profile["title"],
        members=members.copy(),
        doc=profile["description"],
        metadata=[
            {"@type": ANNOTATION + "AssumptionAnnotation", "statement": text}
            for text in profile["assumptions"]
        ],
    )
    return documents


def paths(profile, checkout):
    result = {}

    count = 0

    def walk(state, names, slices, visited):
        nonlocal count
        count += 1
        require(count <= 128, "Too many storyboard paths")
        for source, command, event, target in profile["transitions"]:
            if state != source or target in visited:
                continue
            path = names + [slug(command)]
            steps = slices + (
                ["capture-policy"] if checkout and command == "Capture" else []
            )
            steps.extend([slug(command) + "-slice", "show-" + slug(event)])
            if (
                not any(s == target for s, *_ in profile["transitions"])
                or checkout
                and target == "Uncertain"
            ):
                result["-".join(path)] = {"slices": steps, "last": slug(event)}
            walk(target, path, steps, visited | {target})

    walk(profile["states"][0], [], [], set())
    return result


def manifest(profile):
    raw = (
        "\n---\n".join(json.dumps(doc, indent=2) for doc in entities(profile)) + "\n"
    ).encode()
    require(len(raw) <= 1 << 20, "Model exceeds the native manifest limit")
    return raw


def inspect(profile, path, inspector):
    raw = Path(path).read_bytes()
    require(raw == manifest(profile), "Manifest differs from the proposed model")
    run = subprocess.run(
        [str(inspector), str(path)], capture_output=True, check=False, timeout=30
    )
    require(run.returncode == 0, "Native Atlas inspection failed")
    report = json.loads(run.stdout, object_pairs_hook=unique)
    require(
        report["owner_revision"] == OWNER
        and report["input_kind"] == "raw-native-manifests"
        and report["approval"] == "none"
        and report["authenticity"] == "unattested"
        and report["mathematical_verification"] is False,
        "Unexpected owner or authority",
    )
    (source,) = report["sources"]
    require(
        source["sha256"] == hashlib.sha256(raw).hexdigest(), "Inspected bytes differ"
    )
    model = generate(profile)
    for doc, entity in zip(entities(profile), source["entities"], strict=True):
        kind = doc["kind"][0].lower() + doc["kind"][1:]
        record = entity[kind]
        require(
            record["id"] == identity(profile, doc["metadata"]["name"]),
            "Entity identity changed",
        )
        if kind != "commandSlice":
            continue
        command = record["command"]["command"]["id"]
        rows = [
            row for row in model["scenarios"] if slug(row["when"]) == command["slug"]
        ]
        require(rows, "Unknown native command")
        for row, case in zip(rows, record["scenarios"], strict=True):
            require(
                case["id"] == row["id"]
                and case["when"]["command"]["id"] == command
                and command == identity(profile, slug(row["when"]))
                and [v["event"]["id"] for v in case.get("given", [])]
                == [identity(profile, slug(v)) for v in row["given"]],
                "Scenario input drift",
            )
            if row["then"] is None:
                require(
                    case["reject"]["reasonCode"] == "REFUSED" and "emit" not in case,
                    "Refusal drift",
                )
            else:
                require(
                    [v["event"]["id"] for v in case["emit"]["events"]]
                    == [identity(profile, slug(row["then"]))]
                    and "reject" not in case,
                    "Event drift",
                )
    return report
