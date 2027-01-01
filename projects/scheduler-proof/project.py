"""Specialize production LLBC on the finite control inputs, leaving the ID symbolic."""
import json

from llbc import Crate, IDENTIFIER, NONE, PROTO, Value, some

COMMANDS = "trogon_scheduler_domain::commands"
CODEC = "trogonai_scheduler_proto::codec"
STATES = {
    "Missing": "STATE_VALUE_MISSING", "Enabled": "STATE_VALUE_PRESENT_ENABLED",
    "Disabled": "STATE_VALUE_PRESENT_DISABLED", "Deleted": "STATE_VALUE_DELETED",
}
STATE = PROTO.replace("::v1", "::state::v1")
EVENTS = ("Paused", "Resumed", "Removed", "Completed", "OccurrenceScheduled", "OccurrenceRecorded")
FLAGS = {"none": NONE, "(some false)": some(False), "(some true)": some(True)}


def record(crate, path, **values):
    fields = [field["name"] for field in crate.declaration(path)["Struct"]]
    if not values.keys() <= set(fields):
        raise ValueError(f"Unknown field of {path}")
    # The other fields can be copied but never inspected or used as branch conditions.
    return Value(path.split("::")[-1], tuple(values.get(field, object()) for field in fields))


def events(domain):
    for status, kind in (("Enabled", "Scheduled"), ("Paused", "Paused")):
        state = record(domain, PROTO + "::ScheduleStatus", kind=some(Value(kind, (object(),))))
        yield "Created" + status, record(domain, PROTO + "::ScheduleCreated", status=some(state), schedule=some(object()))
    for kind in EVENTS:
        fields = {}
        if kind.startswith("Occurrence"):
            fields = {"occurrence_at": some(object()), "occurrence_sequence": some(object())}
        yield kind, record(domain, PROTO + "::Schedule" + kind, **fields)


def marshal(proto, event):
    def run(method):
        fn = proto.method(CODEC + "::" + method, PROTO + "::ScheduleEvent")
        match proto.evaluate(fn, event):
            case Value("Ok", (v,)):
                return v
            case other:
                raise ValueError(f"Encoding failed: {other}")

    event_type = run("event_type")
    match run("encode"):
        case [(int(field), Value("RenderedId"))] if 1 <= field <= 15:
            return f".append {json.dumps(event_type)} (stringField {field} id)"
        case other:
            raise ValueError(f"Unexpected encoder output {other}")


def admit_and_decide(domain, proto, terminal, decide, state, command):
    # check_admission pins the generic Rust control flow modeled here. The
    # scheduler classification and admitted decision both come from LLBC.
    match domain.evaluate(terminal, Value("TerminalCheck", (state,))):
        case Value("Some", (Value("Removed", ()),)):
            return ".terminal (status, completed) .Removed"
        case Value("None", ()):
            pass
        case other:
            raise ValueError(f"Unexpected terminal reason {other}")
    match domain.evaluate(decide, Value("Active", (state,)), command):
        case Value("Err", (Value(error, (v,)),)) if v is IDENTIFIER:
            return f".reject .{error} id"
        case Value("Ok", (Value("One", (event,)),)):
            return marshal(proto, event)
        case other:
            raise ValueError(f"Unexpected decision {other}")


def project(domain_path, proto_path):
    proto = Crate(proto_path)
    domain = Crate(domain_path, proto)
    domain.require_variants(STATE + "::StateValue", {*STATES.values(), "STATE_VALUE_UNSPECIFIED"})
    domain.require_variants(PROTO + "::__buffa::oneof::schedule_status::Kind", {"Scheduled", "Paused"})
    domain.require_variants(PROTO + "::__buffa::oneof::schedule_event::Event",
                            {"ScheduleCreated", *("Schedule" + kind for kind in EVENTS)})
    fields = [f["name"] for f in domain.declaration(STATE + "::State")["Struct"]]
    decider = COMMANDS + "::resume_schedule"
    command_type = COMMANDS + "::domain::generated::ResumeSchedule"
    domain.require_variants(COMMANDS + "::domain::generated::StateValue",
                            {"Missing", "PresentEnabled", "PresentDisabled", "Deleted"})
    decide = domain.method(decider + "::decide", command_type)
    domain.require_variants(COMMANDS + "::state::ScheduleTerminalReason", {"Removed"})
    terminal = domain.method(COMMANDS + "::state::terminal_reason", COMMANDS + "::state::ScheduleState")
    restore = domain.method(COMMANDS + "::state::try_from", COMMANDS + "::state::ScheduleState")
    evolve = domain.method(COMMANDS + "::state::evolve", COMMANDS + "::state::ScheduleState")
    command = record(domain, command_type, id=IDENTIFIER)
    if domain.evaluate(domain.method(decider + "::stream_id", command_type), command) is not IDENTIFIER:
        raise ValueError("Resume must target the command schedule")
    step = []
    resume = []
    for status, tag in STATES.items():
        for flag, completed in FLAGS.items():
            state = record(domain, STATE + "::State",
                           state=some(Value(tag)), completed=completed)
            match domain.evaluate(restore, state):
                case Value("Ok", (wrapped,)):
                    pass
                case other:
                    raise ValueError(f"Unexpected snapshot restoration {other}")
            result = admit_and_decide(domain, proto, terminal, decide, wrapped, command)
            resume.append(f"  | .{status}, {flag} => {result}")
            for change, payload in events(domain):
                event = record(domain, PROTO + "::ScheduleEvent", event=some(Value(payload.tag, (payload,))))
                match domain.evaluate(evolve, wrapped, event):
                    case Value("Ok", (Value("ScheduleState", (Value("State", result_fields) as wire, _)),)) as evolved:
                        if domain.evaluate(restore, wire) != evolved:
                            raise ValueError("Restored lifecycle differs from the evolved lifecycle")
                        result = dict(zip(fields, result_fields, strict=True))
                        (next_state,) = (k for k, v in STATES.items() if result["state"] == some(Value(v)))
                        (next_flag,) = (k for k, v in FLAGS.items() if result["completed"] == v)
                        step.append(f"  | .{status}, {flag}, .{change} => (.{next_state}, {next_flag})")
                    case other:
                        raise ValueError(f"Unexpected fold result {other}")
    return HEADER + "\n".join(step) + RESUME + "\n".join(resume) + "\n"


HEADER = """import Std

namespace Scheduler

inductive Status where
  | Missing | Enabled | Disabled | Deleted

inductive Change where
  | CreatedEnabled | CreatedPaused | Removed | Paused | Resumed
  | OccurrenceRecorded | OccurrenceScheduled | Completed

inductive Rejection where
  | ScheduleNotFound | AlreadyActive | AlreadyCompleted

inductive ScheduleTerminalReason where
  | Removed

inductive Output where
  | terminal (state : Status × Option Bool) (reason : ScheduleTerminalReason)
  | reject (reason : Rejection) (id : List UInt8)
  | append (eventType : String) (payload : List UInt8)

-- Single-byte protobuf key and length for a 40-byte rendered schedule ID.
def stringField (field : Nat) (id : List UInt8) : List UInt8 :=
  UInt8.ofNat (8 * field + 2) :: UInt8.ofNat id.length :: id

def evolve : Status → Option Bool → Change → Status × Option Bool
"""

RESUME = """

def resume (id : List UInt8) (status : Status) (completed : Option Bool) : Output :=
  match status, completed with
"""
