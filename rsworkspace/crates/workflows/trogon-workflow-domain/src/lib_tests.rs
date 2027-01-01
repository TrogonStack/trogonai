#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::disallowed_methods,
    reason = "tests call the decider and panic on expectation failures by design"
)]

use trogon_decider::{Decision, DecisionError, EventDecode, EventEncode, EventType, Evolve};
use trogon_decider_testing::evaluate_decision;

use super::*;

/// Runs a command through the engine's admission check and unwraps the domain decision.
///
/// `Decider::decide` takes an `Active<WorkflowState>`, which only the engine can construct, so
/// tests enter through `evaluate_decision` and read the decision out of it.
fn decide(state: WorkflowState, command: &AdvanceWorkflow) -> Result<Decision<AdvanceWorkflow>, WorkflowDecideError> {
    match evaluate_decision::<AdvanceWorkflow>(state, command) {
        Ok((_, events)) => Ok(Decision::events(events)),
        Err(DecisionError::Rejected(error)) => Err(error),
        Err(DecisionError::Terminal { reason, .. }) => panic!("unexpected terminal reason: {reason:?}"),
        Err(DecisionError::Evolve(error)) => panic!("unexpected evolve failure: {error}"),
    }
}

fn state_with(inputs: &[(&str, &str)]) -> WorkflowState {
    WorkflowState {
        bindings: inputs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        ..WorkflowState::default()
    }
}

fn step(id: &str, prompt: &str) -> NodeKind {
    NodeKind::Step {
        id: id.to_owned(),
        agent: "writer".to_owned(),
        prompt: prompt.to_owned(),
        model: None,
        effort: None,
    }
}

#[test]
fn entering_a_step_renders_bindings_into_the_prompt() {
    let state = state_with(&[("task", "ship it"), ("draft.output", "first pass")]);
    let command = AdvanceWorkflow::Enter {
        node: step("review", "review {{task}}: {{draft.output}}"),
    };
    let Decision::Events(events) = decide(state, &command).expect("step enters") else {
        panic!("expected events");
    };
    let events: Vec<WorkflowEvent> = events.into_vec();
    assert_eq!(
        events,
        vec![WorkflowEvent::NodeEntered {
            node_id: "review".into(),
            prompt: "review ship it: first pass".into(),
            agent: "writer".into(),
            model: None,
            effort: None,
        }]
    );
}

#[test]
fn missing_binding_is_rejected_with_a_stable_code() {
    let state = WorkflowState::default();
    let error = decide(
        state,
        &AdvanceWorkflow::Enter {
            node: step("review", "{{missing}}"),
        },
    )
    .expect_err("unbound binding is rejected");
    assert_eq!(error.code(), "invalid-template");
    assert!(error.to_string().contains("missing"));
}

#[test]
fn recording_output_feeds_previous_output_for_the_next_prompt() {
    let entered = state_with(&[]);
    let enter = AdvanceWorkflow::Enter {
        node: step("draft", "draft it"),
    };
    let (after_enter, _) = evaluate_decision::<AdvanceWorkflow>(entered, &enter).expect("enter");
    assert_eq!(after_enter.current, "draft");

    let record = AdvanceWorkflow::Record {
        output: "first pass".into(),
    };
    let (after_record, events) = evaluate_decision::<AdvanceWorkflow>(after_enter, &record).expect("record");
    assert_eq!(after_record.previous.as_deref(), Some("first pass"));
    assert_eq!(
        after_record.resolve("draft.output"),
        Some("first pass"),
        "recorded output binds under the entered node id"
    );
    let events: Vec<WorkflowEvent> = events.into_vec();
    assert_eq!(
        events,
        vec![WorkflowEvent::NodeOutputRecorded {
            node_id: "draft".into(),
            output: "first pass".into(),
        }]
    );
}

#[test]
fn repeat_advances_until_its_limit() {
    let mut state = WorkflowState::default();
    let command = AdvanceWorkflow::Enter {
        node: NodeKind::Repeat {
            id: "loop".into(),
            max_iterations: 2,
        },
    };
    let (first, events) = evaluate_decision::<AdvanceWorkflow>(state.clone(), &command).expect("first");
    let events: Vec<WorkflowEvent> = events.into_vec();
    assert_eq!(events.len(), 2);
    state = first;
    let (second, _) = evaluate_decision::<AdvanceWorkflow>(state.clone(), &command).expect("second");
    state = second;
    assert_eq!(state.repeats.get("loop"), Some(&2));
    let error = decide(state, &command).expect_err("third exceeds the limit");
    assert_eq!(error.code(), "repeat-limit-exhausted");
}

#[test]
fn output_larger_than_budget_is_rejected() {
    let command = AdvanceWorkflow::Record {
        output: "x".repeat(MAX_BYTES + 1),
    };
    let error = decide(WorkflowState::default(), &command).expect_err("too large");
    assert_eq!(error.code(), "output-too-large");
}

#[test]
fn events_round_trip_through_the_wire_codec() {
    let event = WorkflowEvent::NodeEntered {
        node_id: "draft".into(),
        prompt: "draft it".into(),
        agent: "writer".into(),
        model: Some("m".into()),
        effort: None,
    };
    let payload = event.encode().expect("encode");
    let type_url = event.event_type().expect("type");
    let decoded = WorkflowEvent::decode(EventData::new(type_url, &payload))
        .expect("decode")
        .expect("decoded");
    assert_eq!(decoded, event);
    let skipped = WorkflowEvent::decode(EventData::new("other.type", &payload)).expect("skipped");
    assert!(skipped.is_none());
}

#[test]
fn evolve_enforces_the_static_step_budget() {
    let mut state = WorkflowState::default();
    let event = WorkflowEvent::NodeEntered {
        node_id: "n".into(),
        prompt: String::new(),
        agent: String::new(),
        model: None,
        effort: None,
    };
    for _ in 0..MAX_STEPS {
        state = state.evolve(&event).expect("within budget");
    }
    let error = state.evolve(&event).expect_err("over budget");
    assert_eq!(error.code(), "step-budget-exceeded");
}
