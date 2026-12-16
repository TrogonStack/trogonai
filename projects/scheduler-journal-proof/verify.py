"""Check source-derived journal laws and reject stale or incomplete receipts."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import shlex
import subprocess
import sys
import tempfile
import time
import tomllib

from extract import (CONTROLS, HERE, REPO, RUST, SHARED, WORKSPACE, digest, extract, extract_mir, extract_recovery_mir,
                     compiler_env, files, mutate, prepare, setup)
from history import inspection_contracts, render_inspection
from event_clone import event_clone_contracts, validate_event_clone
from render import render_partial
from source import load

OUTPUT = HERE / ".evidence"
RECEIPT = OUTPUT / "result.json"
PROOF_DIAGNOSTICS = REPO / ".trogonai/analysis/journal-source-proof/proof-failures"


class UnapprovedAxiom(ValueError):
    def __init__(self, theorem, axioms):
        self.theorem = theorem
        self.axioms = sorted(axioms)
        super().__init__("Unapproved journal theorem axioms for " + theorem + ": " + ", ".join(self.axioms))


class RetainedProofFailure(ValueError):
    pass


def retain_proof_failure(directory, stage, detail):
    destination = PROOF_DIAGNOSTICS / (str(time.time_ns()) + "." + stage)
    destination.mkdir(parents=True, exist_ok=True)
    (destination / "reason.internal.trogonai.md").write_text(detail + "\n")
    files = [path for path in directory.iterdir() if path.is_file() and path.suffix in {
        ".lean", ".jsonl", ".log", ".llbc", ".mir", ".stdout", ".stderr", ".json"}]
    files.sort(key=lambda path: (path.suffix in {".llbc", ".mir"}, path.name))
    remaining = 64 * 1024 * 1024
    for source in files:
        limit = min(remaining, 8 * 1024 * 1024 if source.suffix in {".lean", ".llbc", ".mir"} else 256 * 1024)
        if limit <= 0:
            break
        with source.open("rb") as stream:
            stream.seek(0, 2)
            size = stream.tell()
            stream.seek(max(0, size - limit))
            tail = stream.read()
        prefix = b"Artifact tail retained; earlier content was truncated.\n\n" if size > limit else b""
        (destination / (source.name + ".internal.trogonai.md")).write_bytes(prefix + tail)
        remaining -= len(tail)
    raise RetainedProofFailure(detail + "; retained proof diagnostics: " + str(destination)) from None

@contextmanager
def verification_directory():
    with tempfile.TemporaryDirectory(dir=OUTPUT) as scratch:
        directory = Path(scratch)
        try:
            yield directory
        except RetainedProofFailure:
            raise
        except Exception as error:
            retain_proof_failure(directory, "gate", str(error))

ALLOWED_AXIOMS = {"propext", "Classical.choice", "Quot.sound"}
REQUIRED_THEOREMS = {
    "encodedEventPreservesFields", "encodedEventsPreserveOrder", "entryConstructorPreservesFields",
    "entryConstructorRejectsZeroRevision", "entryConstructorRequiresNonzeroRevision",
    "entryConstructorRejectsTerminalBeforeGuard", "entryConstructorRequiresTerminalAfterGuard",
    "entryConstructorAcceptsValid", "sourceEventEqualityIsExact", "sourceEventEqualityIsReflexive",
    "sourcePreparedEqualityIsExact", "sourcePreparedEqualityIsReflexive", "sourceSequenceEqualityIsExact",
    "sourceEventSequencePreservesAllEnvelopes", "sourceInspectorSuccessRequiresRetainedEvidence",
    "sourceEventCodecRoundTrip", "sourceEventListCodecRoundTrip", "sourceEventDecoderRejectsDuplicateHeaders",
    "sourceStoredRecordPreservesFields", "sourcePreparedRequestPreservesFields", "sourcePreparedRequestAcceptsValid",
    "sourceStoredCodecRoundTrip", "sourceEncodedBytesComeFromStored", "sourceByteCodecRoundTrip",
    "sourceByteCodecReturnsOriginalAtSuppliedRevision", "sourceInspectorConfirmsExactBatchAtStoredPosition",
    "sourceRecoverCallerSuccessPreservesOriginal", "sourceConfirmedCallerUsesReadOnlyRecovery",
    "sourceReadOnlyWrapperNeverAppends", "sourceRecoverCallerAcceptsValid",
}
REQUIRED_RECOVERY_THEOREMS = {
    "sourceRecoveryTracePreservesRequest", "sourceRecoveryInitialConfirmationStops",
    "sourceRecoveryResendErrorRechecks", "sourceRecoverySuccessHasEvidence",
    "sourceComposedCallerSuccess", "sourceComposedConfirmedRecoveryReadOnly",
    "sourceRecoveryAcceptsInitial", "sourceRecoveryAcceptsAck", "sourceRecoveryAcceptsRecheck",
    "sourceRecoveryRejectsAmbiguousRequest",
}
CHECKER_SOURCES = {
    "falseTheorem": "import Std\nnamespace SchedulerJournal\ntheorem checkerFalse : False := by decide\nend SchedulerJournal\n",
    "sorry": "import Std\nnamespace SchedulerJournal\ntheorem checkerSorry : False := by sorry\nend SchedulerJournal\n",
    "domainAxiom": "import Std\nnamespace SchedulerJournal\naxiom injected : False\ntheorem checkerAxiom : False := injected\nend SchedulerJournal\n#print axioms SchedulerJournal.checkerAxiom\n",
}
CHECKER_OUTCOMES = {"falseTheorem": "kernel rejected false proposition", "sorry": "warning-as-error rejected sorry",
                    "domainAxiom": "axiom audit rejected domain assumption"}
ASSUMPTIONS = [
    "Lean proofs use the recorded mathematical foundations propext, Classical.choice and Quot.sound; placeholders and domain-specific axioms are rejected.",
    "Pinned rustc and Charon preserve the supported source semantics; the reviewed partial projectors are trusted translation code.",
    "Rust unsigned scalars and position wrappers use their mathematical nonnegative value interpretation; exposed operations preserve Eq and Ord.",
    "Command and event identifiers preserve equality, and deterministic event derivation obeys its supplied function; no injectivity is assumed.",
    "Schedule and generic stream-ID Display rendering, identifier Hash/Eq and UUID Serde obey stable value contracts; arbitrary custom side effects and interior-mutating IDs are outside the projection.",
    "Headers expose the canonical sorted map entries; valid existing entries have distinct names and Headers::from_entries restores that representation.",
    "Vec, iterators, Result, Option, HashSet and BTreeMap operations obey the explicit finite-container contracts used by the projectors.",
    "Serde JSON is a fallible typed DTO serializer/parser respecting the compiler-checked schema and attributes; its library implementation is not proved here.",
    "External futures have arbitrary successful or error outcomes; pending is stuttering only after validating the saved values, future provenance and normal continuation. No termination or timeout bound is proved.",
    "Caller properties describe successful finite traces. Error-mapping callback effects, destructors and unwinding are outside that trace model; the read-only append body separately rejects any call.",
    "The recovery coroutine projection is trusted, not a full Rust refinement. Read/append outcomes obey the explicit store contracts; successful append acknowledgements require a backend receipt-validity premise. Journal CAS selection and complete scheduler composition remain unproved.",
    "Cargo.lock registry checksums identify external library and procedural-macro dependencies; the pinned compiler and dependency supply chain are trusted.",
    "Store retention, atomic conditional append and external transport behavior remain the separate storage contract assumptions; JetStream itself is not proved.",
]


def cargo_configurations(workspace, environment):
    workspace = workspace.resolve()
    if workspace != WORKSPACE.resolve():
        if workspace.parent.parent != OUTPUT.resolve():
            raise ValueError("Unsupported extraction snapshot location")
        if any((workspace.parent / ".cargo" / name).exists() or
               (workspace.parent / ".cargo" / name).is_symlink() for name in ("config", "config.toml")):
            raise ValueError("Unplanned snapshot Cargo configuration")
    home = Path(environment["CARGO_HOME"]) if "CARGO_HOME" in environment else Path.home() / ".cargo"
    if not home.is_absolute():
        raise ValueError("Unsupported relative Cargo home")
    directories = {"workspace": workspace / ".cargo", "cargo-home": home}
    output = OUTPUT.resolve()
    for ancestor in (output, *output.parents):
        key = "ancestor-" + hashlib.sha256(os.fsencode(ancestor)).hexdigest()
        directories[key] = ancestor / ".cargo"
    configurations = {}
    def origin(path):
        resolved = path.resolve()
        location = "workspace/" + str(resolved.relative_to(workspace)) if resolved.is_relative_to(workspace) else str(resolved)
        return hashlib.sha256(os.fsencode(location)).hexdigest()
    for key, directory in directories.items():
        active = None
        for name in ("config", "config.toml"):
            path = directory / name
            present = path.exists() or path.is_symlink()
            if present and not path.is_file():
                raise ValueError("Unsupported Cargo configuration file")
            configurations[key + "/" + name] = ({"contents_sha256": digest(path), "origin_sha256": origin(path),
                "symlink_sha256": hashlib.sha256(os.fsencode(os.readlink(path))).hexdigest() if path.is_symlink() else None}
                if present else None)
            if present and active is None:
                active = path
        if active is not None:
            try:
                configuration = tomllib.loads(active.read_text())
            except (OSError, UnicodeError, tomllib.TOMLDecodeError):
                raise ValueError("Unsupported Cargo configuration contents") from None
            if "include" in configuration:
                raise ValueError("Unsupported Cargo configuration include")
    return {"files": configurations, "cargo_home_path_sha256": hashlib.sha256(os.fsencode(home)).hexdigest(),
            "cargo_home_sha256": hashlib.sha256(os.fsencode(home.resolve())).hexdigest()}


def inputs(tools, workspace=WORKSPACE):
    selected = [*HERE.glob("*.py"), *HERE.glob("*.lean"), HERE / "README.md",
                SHARED / "llbc.py", SHARED / "setup.py", SHARED / "toolchain.json",
                REPO / ".config/mise/config.toml", REPO / ".config/mise/mise.lock",
                REPO / ".config/mise/tasks/verification/journal-source-proof",
                REPO / ".github/workflows/ci-journal-source-proof.yml",
                REPO / ".github/workflows/ci-bazel.yml"]
    selected += list((REPO / ".config/mise/tasks/github/workflows/ci-journal-source-proof").glob("*"))
    hashes = {str(path.relative_to(REPO)): digest(path) for path in sorted(selected) if path.is_file()}
    source_files = list(files(workspace))
    hashes.update({str(Path("rsworkspace") / path.relative_to(workspace)): digest(path) for path in source_files})
    links = {str(Path("rsworkspace") / path.relative_to(workspace)): hashlib.sha256(os.readlink(path).encode()).hexdigest()
             for path in source_files if path.is_symlink()}
    tracked = subprocess.check_output(["git", "ls-files", "-z", "--", "rsworkspace"], cwd=REPO).decode().split("\0")
    if any(path and path not in hashes for path in tracked):
        raise ValueError("Tracked Rust source was omitted from extraction input hashes")
    tool_hashes = {tool: digest(tools / tool) for tool in ["charon", "charon-driver"]}
    for executable in ["rustc", "cargo"]:
        executable_path = subprocess.check_output(["rustup", "which", "--toolchain", RUST, executable], text=True).strip()
        tool_hashes[executable] = digest(Path(executable_path))
    for executable in ["lean", "mbx", "rustup"]:
        executable_path = shutil.which(executable)
        if executable_path:
            tool_hashes[executable] = digest(Path(executable_path))
    effective_environment = compiler_env()
    native_variables = {"CC": "cc", "CXX": "c++"}
    native_variables.update({key: value for key, value in effective_environment.items()
                             if key.startswith(("CC_", "CXX_")) or key in {"HOST_CC", "HOST_CXX", "TARGET_CC", "TARGET_CXX"}})
    for variable, fallback in native_variables.items():
        command = shlex.split(effective_environment.get(variable, fallback))
        native_path = shutil.which(command[0]) if command else None
        if native_path:
            tool_hashes[variable] = digest(Path(native_path))
    sdk = effective_environment.get("SDKROOT")
    sdk_identity = {}
    if sdk and sys.platform == "darwin":
        for filename in ["SDKSettings.json", "SDKSettings.plist"]:
            metadata = Path(sdk) / filename
            if metadata.is_file():
                sdk_identity[filename + "_sha256"] = digest(metadata)
        sdk_identity["version"] = subprocess.check_output(["/usr/bin/xcrun", "--sdk", sdk, "--show-sdk-version"], text=True).strip()
    compiler_variables = {key: hashlib.sha256(value.encode()).hexdigest() for key, value in effective_environment.items()
                          if key in {"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC_BOOTSTRAP", "RUSTC_WRAPPER",
                                     "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_TARGET", "CARGO_BUILD_RUSTFLAGS", "CC", "CXX", "SDKROOT",
                                     "CFLAGS", "CXXFLAGS", "MACOSX_DEPLOYMENT_TARGET"}
                          or (key.startswith("CARGO_TARGET_") and key.endswith("_RUSTFLAGS"))
                          or key.startswith("CARGO_PROFILE_")
                          or key.startswith(("CC_", "CXX_", "CFLAGS_", "CXXFLAGS_"))
                          or key in {"HOST_CC", "HOST_CXX", "TARGET_CC", "TARGET_CXX"}}
    return {"files_sha256": hashes, "source_symlinks_sha256": links, "compiler_environment_sha256": compiler_variables,
            "cargo_configurations": cargo_configurations(workspace, effective_environment), "native_sdk": sdk_identity,
            "tools_sha256": tool_hashes,
            "rustc": subprocess.check_output(["rustup", "run", RUST, "rustc", "-Vv"], text=True),
            "lean": subprocess.check_output(["lean", "--version"], text=True).strip()}


def theorem_names(properties, required=None):
    required = REQUIRED_THEOREMS if required is None else required
    names = re.findall(r"^theorem ([A-Za-z_][A-Za-z0-9_]*)", properties, re.MULTILINE)
    if not names or len(set(names)) != len(names):
        raise ValueError("Missing or duplicate journal theorem inventory")
    if not required <= set(names):
        raise ValueError("Missing required journal theorem obligations: " + ", ".join(sorted(required - set(names))))
    return names


def property_theorems(directory):
    original = theorem_names((directory / "Properties.lean").read_text())
    recovery = theorem_names((directory / "RecoveryProperties.lean").read_text(), REQUIRED_RECOVERY_THEOREMS)
    names = original + recovery
    if len(set(names)) != len(names):
        raise ValueError("Duplicate theorem across journal proof modules")
    return names


def audit(log, expected):
    found = {}
    for line in log.splitlines():
        message = json.loads(line)
        if message.get("severity") != "information":
            raise ValueError("Unexpected Lean axiom diagnostic")
        match = re.fullmatch(r"'SchedulerJournal\.([A-Za-z_][A-Za-z0-9_]*)' (does not depend on any axioms|depends on axioms: \[(.*?)\])", message["data"], re.DOTALL)
        if not match or match[1] in found:
            raise ValueError("Unexpected or duplicate Lean axiom result")
        axioms = [] if match[3] is None else re.findall(r"[^\s,\[\]]+", match[3])
        if not set(axioms) <= ALLOWED_AXIOMS:
            raise UnapprovedAxiom("SchedulerJournal." + match[1], set(axioms) - ALLOWED_AXIOMS)
        found[match[1]] = axioms
    if set(found) != set(expected):
        raise ValueError("Missing or unexpected journal theorem axiom inventory")
    return found


def lean(directory, *arguments):
    environment = dict(os.environ, LEAN_PATH=str(directory))
    return subprocess.run(["lean", "-j", "2", "-M", "6144", "-DwarningAsError=true", *arguments],
                          cwd=directory, env=environment, text=True, capture_output=True, timeout=600)


def generate(directory, record, inspect, mir):
    from caller import render_caller
    from recovery import render_recovery
    validate_event_clone(load(inspect))
    (directory / "Source.lean").write_text(render_partial(load(record)))
    (directory / "Inspect.lean").write_text("import Source\nnamespace JournalSource\n" + render_inspection(load(inspect)) + "\nend JournalSource\n")
    (directory / "Caller.lean").write_text("import Source\nnamespace JournalSource\n" + render_caller(mir.read_text(), load(record), load(inspect)) + "\nend JournalSource\n")
    (directory / "Recovery.lean").write_text(render_recovery((directory / "runtime.mir").read_text(), load(inspect)))


def compile_sources(directory):
    for module in ["Source", "Inspect", "Caller", "Recovery"]:
        checked = lean(directory, "-o", module + ".olean", module + ".lean")
        (directory / (module + ".stdout")).write_text(checked.stdout)
        (directory / (module + ".stderr")).write_text(checked.stderr)
        if checked.returncode:
            retain_proof_failure(directory, "source-" + module, "Generated " + module + " did not typecheck")


def retain_lean_timeout(directory, error):
    for name, output in [("timeout.stdout", error.stdout), ("timeout.stderr", error.stderr)]:
        if output is not None:
            (directory / name).write_bytes(output.encode() if isinstance(output, str) else output)
    retain_proof_failure(directory, "timeout", "Lean proof process timed out: " + str(error))


def prove(directory):
    try:
        return prove_inner(directory)
    except RetainedProofFailure:
        raise
    except subprocess.TimeoutExpired as error:
        retain_lean_timeout(directory, error)
    except ValueError as error:
        retain_proof_failure(directory, "proof", str(error))


def prove_inner(directory):
    compile_sources(directory)
    properties = lean(directory, "--json", "-o", "Properties.olean", "Properties.lean")
    (directory / "properties.jsonl").write_text(properties.stdout)
    (directory / "properties.stderr").write_text(properties.stderr)
    if properties.returncode:
        raise ValueError("Journal properties failed")
    recovery = lean(directory, "--json", "-o", "RecoveryProperties.olean", "RecoveryProperties.lean")
    (directory / "recovery-properties.jsonl").write_text(recovery.stdout)
    (directory / "recovery-properties.stderr").write_text(recovery.stderr)
    if recovery.returncode:
        raise ValueError("Recovery composition properties failed")
    names = property_theorems(directory)
    (directory / "Witness.lean").write_text("import Properties\nimport RecoveryProperties\n" + "\n".join("#print axioms SchedulerJournal." + name for name in names) + "\n")
    witness = lean(directory, "--json", "Witness.lean")
    (directory / "axioms.jsonl").write_text(witness.stdout)
    (directory / "axioms.stderr").write_text(witness.stderr)
    if witness.returncode:
        raise ValueError("Journal theorem axiom inspection failed")
    return audit(witness.stdout, names)


def validate_checker_evidence(directory):
    for name, source in CHECKER_SOURCES.items():
        if (directory / (name + ".lean")).read_text() != source:
            raise ValueError("Changed Lean checker control source")
        log = (directory / (name + ".jsonl")).read_text()
        if name == "domainAxiom":
            try:
                audit(log, ["checkerAxiom"])
            except UnapprovedAxiom as error:
                if error.theorem != "SchedulerJournal.checkerAxiom" or error.axioms != ["SchedulerJournal.injected"]:
                    raise
            else:
                raise ValueError("Domain axiom was accepted by journal audit")
        else:
            errors = [json.loads(line) for line in log.splitlines() if json.loads(line).get("severity") == "error"]
            token = "sorry" if name == "sorry" else "False"
            if not any(token in error.get("data", "") for error in errors):
                raise ValueError("Missing actual Lean checker rejection: " + name)
    return CHECKER_OUTCOMES


def checker_controls(directory):
    for name, source in CHECKER_SOURCES.items():
        (directory / (name + ".lean")).write_text(source)
        checked = lean(directory, "--json", name + ".lean")
        expected_exit = 0 if name == "domainAxiom" else 1
        (directory / (name + ".jsonl")).write_text(checked.stdout)
        (directory / (name + ".stderr")).write_text(checked.stderr)
        if checked.returncode != expected_exit:
            raise ValueError("Unexpected Lean checker control exit: " + name)
    return validate_checker_evidence(directory)


def rejection(directory, control):
    try:
        return rejection_inner(directory, control)
    except subprocess.TimeoutExpired as error:
        retain_lean_timeout(directory, error)


def rejection_inner(directory, control):
    try:
        generate(directory, directory / "record.llbc", directory / "inspect.llbc", directory / "scheduler.mir")
    except ValueError as error:
        # Only a projection rejection counts. Compiler extraction failures are handled earlier.
        text = str(error)
        from recovery_controls import PROJECTION_REJECTIONS
        allowed = {
            **PROJECTION_REJECTIONS,
            "skippedPayload": {"Review unsupported compiler source attribute"},
            "eventCloneDropsPayload": {"Review source Event::clone field flow"},
            "idOnlyEnvelope": {"Unsupported iterator equality"},
            "serializedMapperDropsPayload": {"Encoded event mapper field flow differs from encodeEvent"},
            "manualSerializeDropsContent": {"Review unsupported journal Serde implementation"},
            "manualDeserializeRejectsValid": {"Review unsupported journal Serde implementation"},
        }.get(control, set())
        effect_control = control == "headerInsertTwice" and text.startswith("Unsupported HashSet source effect inventory:")
        if text not in allowed and not effect_control:
            raise
        return {"stage": "projection", "reason": "source change rejected by supported projection"}
    compile_sources(directory)
    checked = lean(directory, "--json", "-o", "Properties.olean", "Properties.lean")
    (directory / "properties.jsonl").write_text(checked.stdout)
    (directory / "properties.stderr").write_text(checked.stderr)
    outputs = [("Properties.lean", checked)]
    if checked.returncode == 0:
        recovery = lean(directory, "--json", "RecoveryProperties.lean")
        (directory / "recovery-properties.jsonl").write_text(recovery.stdout)
        (directory / "recovery-properties.stderr").write_text(recovery.stderr)
        outputs.append(("RecoveryProperties.lean", recovery))
    if all(output.returncode == 0 for _, output in outputs):
        raise ValueError("Source mutation was accepted: " + control)
    affected = set()
    public_failures = set()
    errors = []
    for module, output in outputs:
        messages = [json.loads(line) for line in output.stdout.splitlines()]
        module_errors = [message for message in messages if message.get("severity") == "error"
                         and not message.get("data", "").startswith("This simp argument is unused:")
                         and not re.search(r"This linter can be disabled.*linter[.]", message.get("data", ""), re.DOTALL)]
        errors.extend(module_errors)
        lines = (directory / module).read_text().splitlines()
        for error in module_errors:
            before = lines[:error["pos"]["line"]]
            declaration = next((line for line in reversed(before)
                                if line.strip() and not line[0].isspace() and not line.startswith("--")), "")
            theorem = re.match(r"(?P<private>private )?theorem (?P<name>[A-Za-z_][A-Za-z0-9_]*)(?:\s|$)", declaration)
            owner = theorem["name"] if theorem is not None else None
            if owner is None:
                raise ValueError("Unrelated source-control Lean failure")
            affected.add(owner)
            if theorem["private"] is None:
                public_failures.add(owner)
    from recovery_controls import REQUIRED_LAW_FAILURES
    expected = {
        **REQUIRED_LAW_FAILURES,
        "droppedPayload": {"encodedEventPreservesFields", "sourceEventCodecRoundTrip", "sourceStoredRecordPreservesFields"},
        "alwaysReject": {"entryConstructorAcceptsValid", "sourceStoredCodecRoundTrip"},
        "zeroRevision": {"entryConstructorRejectsZeroRevision", "entryConstructorRequiresNonzeroRevision", "entryConstructorAcceptsValid"},
        "terminalAtGuard": {"entryConstructorRejectsTerminalBeforeGuard", "entryConstructorRequiresTerminalAfterGuard"},
        "idOnlyEnvelope": {"sourceInspectorSuccessRequiresRetainedEvidence", "sourceEventEqualityIsExact"},
        "writableConfirmedRoute": {"sourceRecoverCallerSuccessPreservesOriginal", "sourceConfirmedCallerUsesReadOnlyRecovery"},
        "bypassedPreparedReceipt": {"sourceRecoverCallerSuccessPreservesOriginal"},
    }.get(control, set())
    if not errors or not public_failures.intersection(expected):
        raise ValueError("Source control did not fail its intended law: " + control)
    return {"stage": "kernel", "failed_theorems": sorted(affected)}


def controls(tools, workspace, root):
    outcomes = {}
    for control, (file, lane, _, _) in CONTROLS.items():
        directory = root / control
        directory.mkdir()
        for artifact in ["record.llbc", "inspect.llbc", "scheduler.mir", "runtime.mir", "Properties.lean", "RecoveryProperties.lean"]:
            shutil.copyfile(root / artifact, directory / artifact)
        path = workspace / file
        original = path.read_bytes()
        try:
            mutate(path, control)
            mutant = directory / ({"mir": "scheduler.mir", "runtime_mir": "runtime.mir"}.get(lane, lane + ".llbc"))
            if lane == "mir":
                extract_mir(workspace, mutant)
            elif lane == "runtime_mir":
                extract_recovery_mir(workspace, mutant)
            else:
                extract(tools, workspace, lane, mutant)
                load(mutant)
            outcomes[control] = rejection(directory, control)
            outcomes[control]["mutated_compiler_sha256"] = digest(mutant)
        except RetainedProofFailure:
            raise
        except Exception as error:
            retain_proof_failure(directory, "control-" + control, str(error))
        finally:
            path.write_bytes(original)
        shutil.copyfile(mutant, directory / "mutant.llbc")
        (directory / "control.json").write_text(json.dumps(outcomes[control], sort_keys=True) + "\n")
        print("Rejected actual Rust source mutation " + control, flush=True)
    return outcomes


GENERATED = ["Source.lean", "Inspect.lean", "Caller.lean", "Recovery.lean", "Properties.lean", "RecoveryProperties.lean", "Witness.lean", "record.llbc", "inspect.llbc", "scheduler.mir", "runtime.mir", "properties.jsonl", "recovery-properties.jsonl", "axioms.jsonl"] + [control + "/" + name for control in CONTROLS for name in ["mutant.llbc", "control.json"]] + [name + suffix for name in CHECKER_SOURCES for suffix in [".lean", ".jsonl"]]


def check_properties(directory, identity):
    for module in ["Properties.lean", "RecoveryProperties.lean"]:
        original = identity["files_sha256"].get("projects/scheduler-journal-proof/" + module)
        if original is None or digest(directory / module) != original:
            raise ValueError("Copied journal properties differ from recorded source inputs: " + module)


def result(identity, revision, axioms, rejected, contracts, directory):
    check_properties(directory, identity)
    return {"schema": 1, "scope": "scheduler.journal.source", "verified_revision": revision,
            "inputs": identity, "assumptions": ASSUMPTIONS, "library_contracts": contracts,
            "theorems": axioms, "rejected_rust_source_mutations": rejected,
            "rejected_lean_checker_controls": validate_checker_evidence(directory),
            "generated_sha256": {filename: digest(directory / filename) for filename in GENERATED}}


def contract_inventory(directory):
    from caller import caller_contracts
    from recovery import recovery_contracts
    return {"event_clone": event_clone_contracts(load(directory / "inspect.llbc")),
            "inspect": inspection_contracts(load(directory / "inspect.llbc")),
            "caller": caller_contracts((directory / "scheduler.mir").read_text(), load(directory / "record.llbc"), load(directory / "inspect.llbc")),
            "recovery": recovery_contracts((directory / "runtime.mir").read_text(), load(directory / "inspect.llbc"))}


def validate(identity, directory=OUTPUT):
    report = json.loads((directory / "result.json").read_text())
    if report.get("inputs") != identity:
        raise ValueError("Stale journal proof inputs")
    names = property_theorems(directory)
    axioms = audit((directory / "axioms.jsonl").read_text(), names)
    if set(report.get("rejected_rust_source_mutations", {})) != set(CONTROLS):
        raise ValueError("Missing journal source mutation controls")
    rejected = {control: json.loads((directory / control / "control.json").read_text()) for control in CONTROLS}
    for control, outcome in rejected.items():
        if outcome.get("mutated_compiler_sha256") != digest(directory / control / "mutant.llbc"):
            raise ValueError("Inconsistent source mutation artifact: " + control)
        if outcome.get("stage") not in {"projection", "kernel"}:
            raise ValueError("Invalid source mutation rejection stage")
    expected = result(identity, report["verified_revision"], axioms, rejected, contract_inventory(directory), directory)
    if report != expected:
        raise ValueError("Missing, stale or inconsistent journal proof artifacts")
    print("Journal proof evidence matches current source, dependency, tool and projector inputs", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Validate evidence freshness without rerunning the proof")
    args = parser.parse_args()
    tools = setup.check()
    identity = inputs(tools)
    if args.check:
        return validate(identity)
    OUTPUT.mkdir(exist_ok=True)
    RECEIPT.unlink(missing_ok=True)
    try:
        revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip()
        with verification_directory() as root:
            prepare(root / "rsworkspace")
            for module in ["Properties.lean", "RecoveryProperties.lean"]:
                shutil.copyfile(HERE / module, root / module)
            if inputs(tools, root / "rsworkspace") != identity:
                raise ValueError("Journal proof snapshot differs from checkout inputs")
            extract(tools, root / "rsworkspace", "record", root / "record.llbc")
            extract(tools, root / "rsworkspace", "inspect", root / "inspect.llbc")
            extract_mir(root / "rsworkspace", root / "scheduler.mir")
            extract_recovery_mir(root / "rsworkspace", root / "runtime.mir")
            environment = dict(os.environ, JOURNAL_RECORD_LLBC=str(root / "record.llbc"),
                               JOURNAL_INSPECT_LLBC=str(root / "inspect.llbc"), JOURNAL_CALLER_MIR=str(root / "scheduler.mir"), JOURNAL_RECOVERY_MIR=str(root / "runtime.mir"))
            subprocess.run([sys.executable, "-m", "unittest", "discover", "-s", str(HERE), "-p", "test_*.py"],
                           env=environment, check=True, timeout=300)
            generate(root, root / "record.llbc", root / "inspect.llbc", root / "scheduler.mir")
            check_properties(root, identity)
            axioms = prove(root)
            print("Lean accepted " + str(len(axioms)) + " source-derived journal laws", flush=True)
            checker_controls(root)
            rejected = controls(tools, root / "rsworkspace", root)
            contracts = contract_inventory(root)
            if inputs(tools, root / "rsworkspace") != identity or inputs(tools) != identity:
                raise ValueError("Journal source, snapshot, tools or properties changed during verification")
            report = result(identity, revision, axioms, rejected, contracts, root)
            for artifact in GENERATED:
                (OUTPUT / artifact).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(root / artifact, OUTPUT / artifact)
            pending = root / "result.json"
            pending.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
            pending.replace(RECEIPT)
        validate(inputs(tools))
    except BaseException:
        RECEIPT.unlink(missing_ok=True)
        raise


if __name__ == "__main__":
    main()
