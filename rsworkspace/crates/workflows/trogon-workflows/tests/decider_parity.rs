//! Parity between the native workflow decider and the compiled `trogon-workflow-decider`
//! WASM component: identical state/command inputs must produce identical events.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use trogon_decider_wasm_runtime::{WasmDeciderEngine, WasmDeciderModule, WasmEngineConfig};
use trogon_workflow_domain::{AdvanceWorkflow, Binding, NodeKind, RepeatCount, WorkflowEvent, WorkflowState};
use trogon_workflows::decider::{TransitionSource, WorkflowTransition};

fn workflow_wasm() -> Vec<u8> {
    let relative = "../../../target/wasm32-unknown-unknown/release/trogon_workflow_decider.wasm";
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read(&path).unwrap_or_else(|error| {
        panic!(
            "build trogon_workflow_decider.wasm for wasm32-unknown-unknown first (expected {}): {error}",
            path.display()
        )
    })
}

fn workflow_module() -> WasmDeciderModule {
    static MODULE: OnceLock<WasmDeciderModule> = OnceLock::new();
    MODULE
        .get_or_init(|| {
            let engine = WasmDeciderEngine::new(WasmEngineConfig::default()).expect("engine builds");
            WasmDeciderModule::load(engine, &workflow_wasm()).expect("workflow module loads")
        })
        .clone()
}

fn state_with(bindings: &[(&str, &str)]) -> WorkflowState {
    WorkflowState {
        bindings: bindings
            .iter()
            .map(|(name, value)| Binding {
                name: (*name).to_string(),
                value: (*value).to_string(),
            })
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

/// Asserts the native and WASM paths produce identical events for the same input.
fn assert_parity(state: &WorkflowState, command: &AdvanceWorkflow) -> Vec<WorkflowEvent> {
    let native = WorkflowTransition::native()
        .decide(state, command)
        .expect("native decision succeeds");
    assert_eq!(native.source, TransitionSource::Native);

    let wasm = WorkflowTransition::with_wasm(workflow_module())
        .decide(state, command)
        .expect("wasm decision succeeds");
    assert_eq!(wasm.source, TransitionSource::Wasm, "wasm path must be exercised");

    assert_eq!(
        wasm.events, native.events,
        "wasm and native decided different events for the same input"
    );
    native.events
}

#[test]
fn entering_a_step_renders_bindings_identically() {
    let state = state_with(&[("task", "ship it"), ("draft.output", "first pass")]);
    let command = AdvanceWorkflow::enter(step("review", "review {{task}}: {{draft.output}}"));
    let events = assert_parity(&state, &command);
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
fn missing_binding_is_rejected_identically() {
    let state = WorkflowState::default();
    let command = AdvanceWorkflow::enter(step("review", "{{missing}}"));

    let native = WorkflowTransition::native().decide(&state, &command);
    let wasm = WorkflowTransition::with_wasm(workflow_module()).decide(&state, &command);

    let native_error = native.expect_err("native rejects the unbound binding");
    let wasm_error = wasm.expect_err("wasm rejects the unbound binding");
    assert_eq!(wasm_error, native_error, "wasm and native reject with the same error");
}

#[test]
fn recording_output_feeds_previous_output_identically() {
    let entered = state_with(&[("current", "")]);
    let enter = AdvanceWorkflow::enter(step("draft", "draft it"));
    let after_enter = assert_parity(&entered, &enter);

    // Fold the entered event into state natively so `current` is "draft".
    let mut state = entered.clone();
    for event in &after_enter {
        state = trogon_decider::Evolve::evolve(state, event).expect("fold enter");
    }
    let record = AdvanceWorkflow::record("first pass".into());
    let events = assert_parity(&state, &record);
    assert_eq!(
        events,
        vec![WorkflowEvent::NodeOutputRecorded {
            node_id: "draft".into(),
            output: "first pass".into(),
        }]
    );
}

#[test]
fn repeat_advances_identically_until_its_limit() {
    let mut state = WorkflowState::default();
    let command = AdvanceWorkflow::enter(NodeKind::Repeat {
        id: "loop".into(),
        max_iterations: 2,
    });

    let first = assert_parity(&state, &command);
    assert_eq!(first.len(), 2);
    for event in &first {
        state = trogon_decider::Evolve::evolve(state, event).expect("fold repeat");
    }
    let _second = assert_parity(&state, &command);
    state.repeats = vec![RepeatCount {
        id: "loop".into(),
        count: 2,
    }];

    let native = WorkflowTransition::native().decide(&state, &command);
    let wasm = WorkflowTransition::with_wasm(workflow_module()).decide(&state, &command);
    assert_eq!(
        wasm.expect_err("wasm rejects the exhausted repeat"),
        native.expect_err("native rejects the exhausted repeat"),
    );
}

#[test]
fn watch_approval_and_sequence_enter_identically() {
    for node in [
        NodeKind::Approval {
            id: "gate".into(),
            prompt: "Approve {{task}}?".into(),
        },
        NodeKind::Watch {
            id: "pr".into(),
            handler: "github-pr".into(),
        },
        NodeKind::Sequence { id: "seq".into() },
        NodeKind::Parallel { id: "par".into() },
    ] {
        let state = state_with(&[("task", "ship it")]);
        let command = AdvanceWorkflow::enter(node);
        assert_parity(&state, &command);
    }
}
