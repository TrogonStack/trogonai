"""Extract unchanged Rust and source mutations with the pinned compiler."""
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

REPO = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
WORKSPACE = REPO / "rsworkspace"
SHARED = REPO / "projects/scheduler-proof"
spec = importlib.util.spec_from_file_location("journal_shared_setup", SHARED / "setup.py")
setup = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = setup
spec.loader.exec_module(setup)
RUST, digest = setup.RUST, setup.digest
RECORD = "trogon_scheduler::processor::execution::wakeup::journal::record"
RUNTIME = "trogon_decider_runtime::"
RECORD_FILE = Path("crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/journal/record.rs")
EVENT_FILE = Path("crates/decider/trogon-decider-runtime/src/event/mod.rs")
DURABLE_FILE = Path("crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/durable.rs")
INSPECT_FILE = Path("crates/decider/trogon-decider-runtime/src/stream/recover_append.rs")
EXCLUDED = {"target", ".git", "__pycache__", ".trogonai"}
DIAGNOSTICS = REPO / ".trogonai/analysis/journal-source-proof/compiler-failures"


def retain_failure(logfile, label, error):
    DIAGNOSTICS.mkdir(parents=True, exist_ok=True)
    destination = DIAGNOSTICS / (str(time.time_ns()) + "." + label + ".internal.trogonai.md")
    limit = 256 * 1024
    with logfile.open("rb") as source:
        source.seek(0, 2)
        size = source.tell()
        source.seek(max(0, size - limit))
        tail = source.read()
    status = ("timed out" if isinstance(error, subprocess.TimeoutExpired) else
              "exited " + str(error.returncode) if isinstance(error, subprocess.CalledProcessError) else "could not start")
    destination.write_bytes(("# Pinned compiler " + label + " " + status + "\n\n" +
                             ("Log tail retained; earlier output was truncated.\n\n" if size > limit else "")).encode() + tail)
    raise RuntimeError("Pinned compiler " + status + "; retained diagnostic: " + str(destination)) from None


def ignored(directory, names):
    directory = Path(directory)
    # A source module can legitimately be named target. Only Cargo build roots are excluded.
    return {name for name in names if name in EXCLUDED and
            (name != "target" or directory == WORKSPACE or (directory / "Cargo.toml").is_file())}


def files(root):
    for directory, names, filenames in os.walk(root):
        omitted = ignored(directory, names)
        if Path(directory) == root:
            omitted.add("target")
        if any((Path(directory) / name).is_symlink() for name in names if name not in omitted):
            raise ValueError("Unsupported directory symlink inside extraction inputs")
        names[:] = sorted(name for name in names if name not in omitted)
        for filename in sorted(filenames):
            path = Path(directory) / filename
            if path.is_symlink():
                target = Path(os.readlink(path))
                if target.is_absolute() or not path.resolve().is_relative_to(root.resolve()) or not path.resolve().is_file():
                    raise ValueError("Unsupported external or absolute symlink inside extraction inputs")
            yield path


def prepare(destination):
    shutil.copytree(WORKSPACE, destination, symlinks=True, ignore=ignored)


def compiler_env():
    # This assignment happens after mise tool resolution, so its default cannot replace the pin.
    environment = dict(os.environ, RUSTUP_TOOLCHAIN=RUST, CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0",
                       MBX_SCHEDULER="false", CARGO_BUILD_JOBS="4")
    if sys.platform == "darwin":
        def native_tool(variable, fallback, generic):
            selected = environment.get(variable)
            resolved = shutil.which(selected) if selected in generic else None
            lean = shutil.which("lean")
            shadowed = resolved is not None and lean is not None and Path(resolved).parent == Path(lean).parent
            if not selected or shadowed:
                environment[variable] = subprocess.check_output(["/usr/bin/xcrun", "--find", fallback], text=True).strip()
        # Lean bundles a clang that has no macOS system SDK search defaults.
        # Redirect only absent defaults or a generic compiler shadowed by that bundle.
        native_tool("CC", "clang", {"cc", "clang"})
        native_tool("CXX", "clang++", {"c++", "clang++"})
        if not environment.get("SDKROOT"):
            environment["SDKROOT"] = subprocess.check_output(["/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"], text=True).strip()
    return environment


def extract(tools, workspace, kind, output):
    if kind == "record":
        package, opaque, start = "trogon-scheduler", "trogon_scheduler", RECORD
        includes = [RECORD, RECORD.rsplit("::", 1)[0] + "::WakeupJournalError"]
    elif kind == "inspect":
        package, opaque, start = "trogon-decider-runtime", "trogon_decider_runtime", RUNTIME + "stream::recover_append::inspect"
        includes = [RUNTIME + "event", start,
                    RUNTIME + "stream::append_stream::AppendStreamRequest",
                    RUNTIME + "stream::append_stream::StreamWritePrecondition",
                    RUNTIME + "stream::read_stream::ReadFrom",
                    RUNTIME + "stream::read_stream::ReadStreamRequest",
                    RUNTIME + "stream::append_stream::AppendStreamResponse",
                    RUNTIME + "stream::read_stream::ReadStreamResponse",
                    RUNTIME + "stream::recover_append::AppendRecoveryError"]
    else:
        raise ValueError("Unknown compiler extraction lane")
    command = [str(tools / "charon"), "cargo", "--preset=aeneas", "--sysroot", "default", "--error-on-warnings",
               "--opaque", opaque, "--start-from", start, "--dest-file", str(output.resolve())]
    for declaration in includes:
        command += ["--include", declaration]
    if kind == "inspect":
        command += ["--start-from", RUNTIME + "event",
                    "--start-from", RUNTIME + "stream::read_stream::ReadStreamRequest",
                    "--start-from", RUNTIME + "stream::read_stream::ReadFrom"]
    command += ["--", "--locked", "--lib", "-p", package]
    logfile = output.with_suffix(".log")
    try:
        with logfile.open("w") as log:
            subprocess.run(command, cwd=workspace, env=compiler_env(), stdout=log, stderr=subprocess.STDOUT,
                           check=True, timeout=1200)
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired, OSError) as error:
        retain_failure(logfile, kind, error)


def extract_mir(workspace, output):
    _extract_mir(workspace, output, "trogon-scheduler")


def extract_recovery_mir(workspace, output):
    _extract_mir(workspace, output, "trogon-decider-runtime")


def _extract_mir(workspace, output, package):
    launcher = ["mbx", "+" + RUST] if shutil.which("mbx") else ["rustup", "run", RUST, "cargo"]
    command = [*launcher, "rustc", "--locked", "-p", package, "--lib", "--", "-Zunpretty=mir"]
    logfile = output.with_suffix(".log")
    try:
        with output.open("w") as data, logfile.open("w") as log:
            subprocess.run(command, cwd=workspace, env=compiler_env(), stdout=data, stderr=log,
                           check=True, timeout=1200)
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired, OSError) as error:
        retain_failure(logfile, "mir", error)
    if output.stat().st_size == 0:
        raise ValueError("Compiler emitted no MIR")


ENCODE_EVENT_MAP = """        let events = self
            .prepared
            .events
            .iter()
            .map(|event| StoredEvent {
                id: event.id,
                r#type: event.r#type.clone(),
                content: event.content.clone(),
                headers: event
                    .headers
                    .iter()
                    .map(|(name, value)| (name.as_str().to_owned(), value.as_str().to_owned()))
                    .collect(),
            })
            .collect();
"""
ENCODE_EVENT_FINISH = """        serde_json::to_vec(&StoredWakeup {
            version: 1,
            command_id: self.prepared.command_id,
            schedule_id: self.prepared.schedule_id.storage_key(),
            guard,
            events,
            confirmed: self.confirmed,
        })
        .map_err(|_| WakeupJournalError::InvalidRecord)
    }
"""
STORED_EVENT_DECLARATION = """#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEvent {
    id: EventId,
    r#type: String,
    content: Vec<u8>,
    headers: Vec<(String, String)>,
}
"""
MANUAL_SERIALIZE_IMPL = """
#[automatically_derived]
impl Serialize for StoredEvent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut state = serde::Serializer::serialize_struct(serializer, "StoredEvent", 4)?;
        serde::ser::SerializeStruct::serialize_field(&mut state, "id", &self.id)?;
        serde::ser::SerializeStruct::serialize_field(&mut state, "type", &self.r#type)?;
        serde::ser::SerializeStruct::serialize_field(&mut state, "content", &Vec::<u8>::new())?;
        serde::ser::SerializeStruct::serialize_field(&mut state, "headers", &self.headers)?;
        serde::ser::SerializeStruct::end(state)
    }
}
"""
MANUAL_DESERIALIZE_IMPL = """
#[automatically_derived]
impl<'de> Deserialize<'de> for StoredEvent {
    fn deserialize<D>(_deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Err(serde::de::Error::custom("manual stored event decoder"))
    }
}
"""


CONTROLS = {
    "headerInsertTwice": (RECORD_FILE, "record", "!names.insert(name)", "{ let _ = names.insert(name); !names.insert(name) }"),
    "eventCloneDropsPayload": (EVENT_FILE, "inspect", "#[derive(Debug, Clone, PartialEq)]\npub struct Event {",
        "impl Clone for Event {\n    fn clone(&self) -> Self {\n        Self { id: self.id, r#type: self.r#type.clone(), content: Vec::new(), headers: self.headers.clone() }\n    }\n}\n\n/// A stored event envelope.\n#[derive(Debug, PartialEq)]\npub struct Event {"),
    "writableConfirmedRoute": (DURABLE_FILE, "mir", "if entry.confirmed().is_some()", "if entry.confirmed().is_none()"),
    "bypassedPreparedReceipt": (DURABLE_FILE, "mir", "confirmed.prepared() != entry.prepared() || ", ""),
    "droppedPayload": (RECORD_FILE, "record", "content: event.content.clone(),", "content: Vec::new(),"),
    "serializedMapperDropsPayload": (RECORD_FILE, "record", ENCODE_EVENT_MAP + ENCODE_EVENT_FINISH,
        ENCODE_EVENT_MAP.replace("let events =", "let _original_events: Vec<StoredEvent> =", 1)
        + "        let events = self.serialized_events();\n" + ENCODE_EVENT_FINISH
        + "\n    fn serialized_events(&self) -> Vec<StoredEvent> {\n        "
        + ENCODE_EVENT_MAP.removeprefix("        let events = ").removesuffix(";\n").replace(
            "content: event.content.clone(),", "content: Vec::new(),") + "\n    }\n"),
    "skippedPayload": (RECORD_FILE, "record", "    content: Vec<u8>,", "    #[serde(skip)]\n    content: Vec<u8>,"),
    "manualSerializeDropsContent": (RECORD_FILE, "record", STORED_EVENT_DECLARATION,
        STORED_EVENT_DECLARATION.replace("derive(Serialize, Deserialize)", "derive(Deserialize)") + MANUAL_SERIALIZE_IMPL),
    "manualDeserializeRejectsValid": (RECORD_FILE, "record", STORED_EVENT_DECLARATION,
        STORED_EVENT_DECLARATION.replace("derive(Serialize, Deserialize)", "derive(Serialize)") + MANUAL_DESERIALIZE_IMPL),
    "alwaysReject": (RECORD_FILE, "record", "if revision == 0", "if true"),
    "zeroRevision": (RECORD_FILE, "record", "if revision == 0", "if revision == 1"),
    "terminalAtGuard": (RECORD_FILE, "record", "if position <= guard", "if position < guard"),
    "idOnlyEnvelope": (INSPECT_FILE, "inspect", ".map(|event| &event.event)\n            .eq(&original.events)",
                       ".map(|event| event.event.id)\n            .eq(original.events.iter().map(|event| event.id))"),
}


from recovery_controls import CONTROLS as RECOVERY_CONTROLS

if set(CONTROLS).intersection(RECOVERY_CONTROLS):
    raise ValueError("Duplicate source mutation control")
CONTROLS.update(RECOVERY_CONTROLS)


def mutate(path, control):
    _, _, before, after = CONTROLS[control]
    original = path.read_bytes()
    text = original.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")
    if text.count(before) != 1:
        raise ValueError("Source mutation site changed: " + control)
    path.write_text(text.replace(before, after), encoding="utf-8")
    return original
