"""Create and authenticate the two Scheduler scenarios against a local Atlas writer."""

import base64
import json
import re
import secrets
import tempfile
from pathlib import Path

from local import (
    digest,
    encode,
    environment,
    port,
    read,
    ready,
    require,
    run,
    save,
    service,
    write,
)

CONTEXT = "scheduler"
MODEL = "resume-schedule-model"
TITLE = "Reject a delayed Resume after schedule removal"


def manifests(project):
    documents = []
    members = []

    def identity(name, ns=CONTEXT):
        return {"namespace": ns, "slug": name, "version": "1"}

    def add(kind, name, description, ns=CONTEXT, **fields):
        family = "strategic" if kind in ("Project", "Domain", "Subdomain", "BoundedContext") else "eventmodel"
        documents.append({
            "apiVersion": f"{family}.atlas.trogonstack.com/v1alpha1", "kind": kind,
            "metadata": {"name": name, "namespace": ns},
            "spec": {"title": name.replace("-", " ").capitalize(), "doc": description, **fields},
        })
        if kind not in ("Project", "EventModel"):
            key = re.sub(r"(?<!^)([A-Z])", r"_\1", kind).upper()
            members.append({"kind": "ENTITY_KIND_" + key, "id": identity(name, ns)})

    owner = {"id": identity(project, project)}
    add("Project", project, TITLE, project)
    add("Domain", project, "Schedule management.", project, project=owner)
    add("Subdomain", "scheduling", "Control scheduled work.", project, domain=owner,
        classification="CLASSIFICATION_CORE")
    add("BoundedContext", CONTEXT, "Own the schedule lifecycle.",
        realizes=[{"id": identity("scheduling", project)}])
    add("Swimlane", "schedule", "One schedule.", order=1, streamId="schedule-{schedule_id}")
    add("Persona", "operator", "Manage a schedule.", role="operator")
    add("Ui", "schedule-page", "Inspect and resume a schedule.")
    schema = {"@type": "type.googleapis.com/trogonatlas.schema.v1alpha1.Schema",
              "fields": [{"name": "schedule_id", "type": {"uuid": {}}}]}
    lane = {"id": identity("schedule")}
    for change in ("created", "paused", "removed", "resumed"):
        add("Event", "schedule." + change, f"The schedule was {change}.", schema=schema, swimlane=lane)
    add("Command", "resume-schedule", TITLE, schema=schema, swimlane=lane)
    command = {"command": {"id": identity("resume-schedule")}}
    human = {"persona": {"persona": {"id": identity("operator")}},
             "ui": {"ui": {"id": identity("schedule-page")}}}

    def event(name):
        return {"event": {"id": identity("schedule." + name)}}

    emitted = [event("resumed")]
    add("CommandSlice", "resume", TITLE, command=command, **human, emittedEvents=emitted, scenarios=[
        {"id": "removed", "title": "Removal is final", "doc": TITLE,
         "given": [event("created"), event("paused"), event("removed")], "when": command,
         "reject": {"reasonCode": "SCHEDULE_DELETED", "doc": "DecisionError::Terminal { state, reason: ScheduleTerminalReason::Removed }"}},
        {"id": "paused", "title": "A paused schedule resumes", "doc": "Emit ScheduleResumed.",
         "given": [event("created"), event("paused")], "when": command, "emit": {"events": emitted}},
    ])
    view = {"readModel": {"id": identity("schedule-status")}}
    updates = [event(name) for name in ("created", "paused", "removed", "resumed")]
    add("ReadModel", "schedule-status", "Schedule history and current status.", schema=schema,
        key=["schedule_id"], sourceEvents=[change["event"] for change in updates])
    add("ReadModelSlice", "show-resumed", "Display the resumed schedule.", readModel=view,
        sourceEvents=emitted, projectionRole="PROJECTION_ROLE_UPSERT",
        scenarios=[{"id": "refreshed", "title": "Show the schedule", "doc": "Resume is visible.",
                    "when": emitted, "then": view}])
    add("ReadModelSlice", "prior-status", "Record schedule history before Resume.", readModel=view,
        sourceEvents=updates[:-1], projectionRole="PROJECTION_ROLE_UPSERT",
        scenarios=[{"id": "removed", "title": "Show removal", "doc": "Removal is visible.",
                    "when": updates[:-1], "then": view}])
    add("Storyboard", "resume-story", "Resume an existing paused schedule.",
        entry={"human": human, "readModel": view}, outcome={"events": emitted},
        slices=[{"id": identity("resume")}, {"id": identity("show-resumed")}])
    add("EventModel", MODEL, TITLE, members=members)
    return b"\n---\n".join(map(encode, documents))


def export(state, project, atlas, nats):
    binaries = atlas / "rsworkspace/target/debug"
    token = secrets.token_hex(32)
    key = run(["openssl", "genpkey", "-algorithm", "ed25519"])
    public = run(["openssl", "pkey", "-pubout"], data=key)
    number = port()
    address = f"127.0.0.1:{number}"
    with tempfile.TemporaryDirectory(dir=state) as directory:
        home = Path(directory)
        source = home / "model.yaml"
        bundle = home / "bundle.json"
        trusted = home / "issuer.pem"
        save(source, manifests(project))
        save(trusted, public)
        server = [binaries / "trogon-atlas-server", "--listen", address, "--nats-url", nats,
                  "--attested-signing-key-env", "ATLAS_SIGNING_KEY"]
        auth = {"TROGON_ATLAS_AUTH_TOKEN": token}
        with service(server, home, **auth, ATLAS_SIGNING_KEY=key.decode()) as process:
            ready(process, number)
            cli = [binaries / "trogon-atlas", "--endpoint", f"http://{address}", "--format", "json"]
            env = environment(home, **auth)
            run([*cli, "apply", "-f", source], cwd=home, env=env)
            run([*cli, "export-attested", f"{CONTEXT}/{MODEL}", "-o", bundle], cwd=home, env=env)
        checked = run([*cli, "verify", bundle, "--trusted-key", trusted], cwd=home, env=environment(home))
        return read(bundle), public, json.loads(checked)


def check_resume_contract(manifests):
    documents = manifests.split("\n---\n")

    def member(kind, name):
        identity = f"kind: {kind}\nmetadata:\n  name: {name}\n  namespace: scheduler\nspec:\n"
        found = [doc.split(identity, 1)[1] for doc in documents if identity in doc]
        require(len(found) == 1, "missing or ambiguous Atlas command")
        return found[0]

    command = member("Command", "resume-schedule")
    fields = command.partition("    fields:\n")[2].partition("  swimlane:")[0]
    require(fields == "    - name: schedule_id\n      type:\n        uuid: {}\n",
            "ResumeSchedule comparison requires exactly one UUID field")
    scenario = member("CommandSlice", "resume")
    require("  command:\n    command: resume-schedule\n" in scenario
            and "    given:\n    - schedule.created\n    - schedule.paused\n    - schedule.removed\n"
            "    id: removed\n    reject:" in scenario
            and "      reasonCode: SCHEDULE_DELETED\n" in scenario
            and "    emit:\n      events:\n      - schedule.resumed\n    given:\n    - schedule.created\n"
            "    - schedule.paused\n    id: paused\n" in scenario
            and scenario.count("    when: resume-schedule") == 2, "unexpected ResumeSchedule behavior")


def verify(state, project):
    bundle = read(state / "atlas.json")
    report = read(state / "verification.json")
    expected = {"namespace": CONTEXT, "slug": MODEL, "version": "1"}
    require(bundle["format"] == "trogonatlas.attested-model.v2"
            and bundle["scope"] == {"eventModelId": expected, "lens": {"unrestricted": True}}
            and bundle["state"]["mode"] == "MODE_CURRENT"
            and bundle["completeness"] == {"state": "STATE_COMPLETE"}
            and not bundle.get("unresolved") and not bundle.get("skipped"), "invalid Atlas baseline")
    validation = bundle["validation"]
    checks = validation["coverage"]["checks"]
    require({c["checkId"] for c in checks} == {"model", "strategic"}
            and all(c["state"] == "STATE_COMPLETED" for c in checks)
            and all(issue["severity"] in ("SEVERITY_INFO", "SEVERITY_WARNING")
                    for issue in validation.get("issues", [])), "Atlas validation blocked")
    require(f"  project: {project}\n" in bundle["externalManifests"]
            and TITLE in bundle["manifests"], "unexpected Atlas project or command title")
    check_resume_contract(bundle["manifests"])
    signature = bundle.pop("signature")
    claimed = bundle.pop("bundleDigest")
    require(claimed == digest(b"trogonatlas.attested-model.bundle.v2\0" + encode(bundle)),
            "Atlas bundle digest mismatch")
    public = state / "issuer.pem"
    der = run(["openssl", "pkey", "-pubin", "-in", public, "-outform", "DER"])
    require(signature["algorithm"] == "ALGORITHM_ED25519" and signature["keyId"] == digest(der[-32:])
            and report["ok"] is True
            and report["data"] == {"authenticity": "authenticated", "complete": True,
                                   "bundle_digest": claimed, "signing_key_id": signature["keyId"],
                                   "incomplete_reasons": [], "unresolved": []}, "untrusted Atlas export")
    with tempfile.TemporaryDirectory() as directory:
        message, proof = Path(directory) / "message", Path(directory) / "proof"
        message.write_bytes(b"trogonatlas.attested-model.signature.v1\0" + bytes.fromhex(claimed))
        proof.write_bytes(base64.b64decode(signature["value"], validate=True))
        run(["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", public,
             "-rawin", "-in", message, "-sigfile", proof])
    return "sha256:" + claimed


def issuer_digest(public):
    return digest(run(["openssl", "pkey", "-pubin", "-in", public, "-outform", "DER"]))


def publish_local(state, project, atlas, nats):
    bundle, public, checked = export(state, project, atlas, nats)
    write(state / "atlas.json", bundle)
    save(state / "issuer.pem", public)
    write(state / "verification.json", checked)
    return {"design_ref": verify(state, project), "issuer_digest": issuer_digest(state / "issuer.pem")}


def import_signed(state, project, atlas, bundle, issuer):
    require(bundle and issuer and bundle.is_file() and issuer.is_file()
            and 0 < bundle.stat().st_size <= 4_000_000 and 0 < issuer.stat().st_size < 4096,
            "supply a signed Atlas export and the trusted issuer public key")
    public = run(["openssl", "pkey", "-pubin", "-in", issuer, "-pubout"])
    trusted = state / "issuer.pem"
    document = state / "atlas.json"
    save(trusted, public)
    write(document, read(bundle))
    cli = atlas / "rsworkspace/target/debug/trogon-atlas"
    checked = run([cli, "--format", "json", "verify", document, "--trusted-key", trusted],
                  cwd=state, env=environment(state))
    write(state / "verification.json", json.loads(checked))
    return verify(state, project)
