use trogon_decider::{Decider, Decision, EventData, EventDecode, EventEncode, EventType, WritePrecondition};
use trogon_decider_guest_sdk::CommandDiagnosticParts;

use super::*;
use crate::ir::{ScenarioStep, StepExpectation};

#[test]
fn native_and_wasm_command_diagnostics_preserve_the_same_ordered_causes() {
    let details = vec![
        ("cause.0".to_string(), "duplicate schedule".to_string()),
        ("cause.1".to_string(), "id in use".to_string()),
    ];
    let native = WireCommandDiagnostic::from(CommandDiagnosticParts {
        code: "already-exists".to_string(),
        diagnostic: trogon_decider_guest_sdk::ErrorDetails {
            message: "schedule already exists".to_string(),
            details: details.clone(),
        },
    });
    let wasm = WireCommandDiagnostic::from(trogon_decider_wit::host::CommandDiagnostic {
        code: "already-exists".to_string(),
        diagnostic: trogon_decider_wit::host::ErrorDetails {
            message: "schedule already exists".to_string(),
            details: details.clone(),
        },
    });
    assert_eq!(native, wasm);
    assert_eq!(native.details, details);
    assert_eq!(native.to_string(), "already-exists: schedule already exists");
}

fn command_diagnostic_parts() -> CommandDiagnosticParts {
    CommandDiagnosticParts {
        code: "rejected".to_string(),
        diagnostic: trogon_decider_guest_sdk::ErrorDetails {
            message: "nope".to_string(),
            details: Vec::new(),
        },
    }
}

#[test]
fn native_decide_error_view_routes_rejected_and_faulted() {
    assert!(matches!(
        NativeDecideError::rejected(command_diagnostic_parts()),
        NativeDecideError::Rejected(_)
    ));
    assert!(matches!(
        NativeDecideError::faulted(command_diagnostic_parts()),
        NativeDecideError::Faulted(_)
    ));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CounterEvent {
    amount: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("counter codec error")]
struct CounterCodecError;

impl EventEncode for CounterEvent {
    type Error = CounterCodecError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.amount.to_le_bytes().to_vec())
    }
}

impl EventType for CounterEvent {
    type Error = CounterCodecError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok("counter.Incremented")
    }
}

impl EventDecode for CounterEvent {
    type Error = CounterCodecError;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        if event.event_type != "counter.Incremented" {
            return Ok(None);
        }
        let bytes: [u8; 4] = event.payload.try_into().map_err(|_| CounterCodecError)?;
        Ok(Some(CounterEvent {
            amount: u32::from_le_bytes(bytes),
        }))
    }
}

struct Increment {
    amount: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum CounterError {
    #[error("increment would exceed the counter ceiling")]
    TooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid counter event")]
struct CounterEvolveError;

#[derive(Default, PartialEq, Eq, Debug)]
struct CounterState(i64);

impl trogon_decider::Evolve<CounterEvent> for CounterState {
    type Error = CounterEvolveError;

    fn evolve(self, event: &CounterEvent) -> Result<Self, Self::Error> {
        Ok(Self(self.0 + i64::from(event.amount)))
    }
}

impl trogon_decider::Terminal for CounterState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: trogon_decider::TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

impl Decider for Increment {
    type StreamId = str;
    type State = CounterState;
    type Event = CounterEvent;
    type DecideError = CounterError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        "counter"
    }

    fn decide(state: trogon_decider::Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.0 + i64::from(command.amount) > 100 {
            return Err(CounterError::TooLarge);
        }
        Ok(Decision::event(CounterEvent { amount: command.amount }))
    }
}

fn increment_envelope(amount: u32) -> WireEnvelope {
    WireEnvelope::new("counter.Increment", amount.to_le_bytes().to_vec())
}

fn incremented_envelope(amount: u32) -> WireEnvelope {
    WireEnvelope::new("counter.Incremented", amount.to_le_bytes().to_vec())
}

struct CounterBundle;

impl NativeDeciderBundle for CounterBundle {
    type State = CounterState;

    fn stream_id(_command: &WireEnvelope) -> Result<String, WireCommandDiagnostic> {
        Ok("counter".to_string())
    }

    fn evolve(state: Self::State, event: &WireEnvelope) -> Result<Self::State, ReplayError> {
        native_evolve_one::<Increment>(state, event)
    }

    fn decide(
        command: &WireEnvelope,
        state: Self::State,
    ) -> Result<(Self::State, Vec<WireEnvelope>), NativeDecideError> {
        let bytes: [u8; 4] = command
            .payload
            .as_slice()
            .try_into()
            .map_err(|_| NativeDecideError::faulted(command_diagnostic_parts()))?;
        let amount = u32::from_le_bytes(bytes);
        native_decide(&Increment { amount }, state)
    }
}

#[test]
fn run_native_accepts_and_folds_events_across_steps() {
    let mut scenario = ScenarioIr::new("increment twice");
    scenario.steps.push(ScenarioStep {
        when: increment_envelope(10),
        expect: StepExpectation::Accepted,
    });
    scenario.steps.push(ScenarioStep {
        when: increment_envelope(20),
        expect: StepExpectation::Accepted,
    });

    let run = run_native::<CounterBundle>(&scenario).expect("scenario runs");
    assert_eq!(run.steps.len(), 2);
    assert_eq!(run.steps[0], StepOutcome::Events(vec![incremented_envelope(10)]));
    assert_eq!(run.steps[1], StepOutcome::Events(vec![incremented_envelope(20)]));
}

#[test]
fn run_native_reports_rejection_once_ceiling_is_exceeded() {
    let mut scenario = ScenarioIr::new("increment past the ceiling");
    scenario.steps.push(ScenarioStep {
        when: increment_envelope(90),
        expect: StepExpectation::Accepted,
    });
    scenario.steps.push(ScenarioStep {
        when: increment_envelope(90),
        expect: StepExpectation::Rejected,
    });

    let run = run_native::<CounterBundle>(&scenario).expect("scenario runs");
    assert_eq!(run.steps.len(), 2);
    assert!(matches!(&run.steps[1], StepOutcome::Rejected(outcome) if outcome.code == "rejected"));
}

#[test]
fn run_native_restores_given_and_accepted_events_after_rejections_and_faults() {
    let mut scenario = ScenarioIr::new("continue at the last accepted value");
    scenario.given.push(incremented_envelope(10));
    for (when, expect) in [
        (increment_envelope(55), StepExpectation::Accepted),
        (increment_envelope(36), StepExpectation::Rejected),
        (
            WireEnvelope::new("counter.Increment", []),
            StepExpectation::Error("nope".into()),
        ),
        (increment_envelope(36), StepExpectation::Rejected),
        (increment_envelope(35), StepExpectation::Accepted),
        (increment_envelope(1), StepExpectation::Rejected),
    ] {
        scenario.steps.push(ScenarioStep { when, expect });
    }

    let run = run_native::<CounterBundle>(&scenario).unwrap();
    assert_eq!(run.steps[0], StepOutcome::Events(vec![incremented_envelope(55)]));
    assert!(matches!(run.steps[1], StepOutcome::Rejected(_)));
    assert!(matches!(run.steps[2], StepOutcome::Faulted(_)));
    assert!(matches!(run.steps[3], StepOutcome::Rejected(_)));
    assert_eq!(run.steps[4], StepOutcome::Events(vec![incremented_envelope(35)]));
    assert!(matches!(run.steps[5], StepOutcome::Rejected(_)));
}

#[test]
fn run_native_replays_given_history_before_the_first_step() {
    let mut scenario = ScenarioIr::new("given seeds state");
    scenario.given.push(incremented_envelope(50));
    scenario.steps.push(ScenarioStep {
        when: increment_envelope(60),
        expect: StepExpectation::Rejected,
    });

    let run = run_native::<CounterBundle>(&scenario).expect("scenario runs");
    assert_eq!(run.steps.len(), 1);
    assert!(matches!(&run.steps[0], StepOutcome::Rejected(_)));
}

#[test]
fn run_native_resolves_the_first_steps_stream_id() {
    let mut scenario = ScenarioIr::new("stream id resolves");
    scenario.steps.push(ScenarioStep {
        when: increment_envelope(10),
        expect: StepExpectation::Accepted,
    });

    let run = run_native::<CounterBundle>(&scenario).expect("scenario runs");
    assert_eq!(run.stream_id, Some(StreamIdResolution::Resolved("counter".to_string())));
}

#[test]
fn run_native_reports_no_stream_id_for_an_empty_scenario() {
    let scenario = ScenarioIr::new("no steps");

    let run = run_native::<CounterBundle>(&scenario).expect("scenario runs");
    assert!(run.stream_id.is_none());
}
