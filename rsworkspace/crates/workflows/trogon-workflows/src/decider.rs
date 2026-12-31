//! Host adapter that invokes the WASM workflow decider for workflow transitions.
//!
//! The native workflow server drives transitions with the pure Rust logic in
//! [`trogon_workflow_domain`]. This module lets the same transition be evaluated by the
//! compiled `trogon-workflow-decider` component instead, while keeping every side effect
//! (scheduler, NATS, journals, connectors, timers, process dispatch, filesystem
//! authorization) native: the adapter only hands the guest the run's decision state and one
//! [`AdvanceWorkflow`] command, and reads back the events it decides.
//!
//! When no WASM module is loaded, or when the guest faults, the adapter falls back to the
//! native [`Decider`] path so a missing or broken component never blocks a workflow run.
//! A *domain rejection* (a missing binding, an exhausted repeat limit, and so on) is not a
//! fault: it is returned to the caller exactly as the native path returns it.

use trogon_decider::{EventData, EventDecode, StateSnapshot, evaluate_decision};
use trogon_decider_wasm_runtime::{GuestDomainError, StatelessDecisionError, WasmDeciderModule};
use trogon_decider_wit::host::{AnyEnvelope, CommandEnvelope};
use trogon_workflow_domain::{
    ADVANCE_WORKFLOW_TYPE_URL, AdvanceWorkflow, WORKFLOW_STATE_SCHEMA_VERSION, WorkflowDecideError, WorkflowEvent,
    WorkflowState,
};

/// Error returned by [`WorkflowTransition::decide`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowTransitionError {
    /// The decider rejected the command by a domain rule (native or guest alike).
    #[error(transparent)]
    Rejected(#[from] WorkflowDecideError),
    /// The guest produced output the host could not translate back to workflow events.
    #[error("workflow wasm decider faulted: {0}")]
    Wasm(String),
}

/// Where a transition decision was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionSource {
    /// The native [`AdvanceWorkflow`] `Decider` evaluated the command.
    Native,
    /// The compiled WASM workflow decider evaluated the command.
    Wasm,
}

/// One workflow transition decision, plus which path produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionOutcome {
    /// The decided workflow events, in order.
    pub events: Vec<WorkflowEvent>,
    /// Whether the native or WASM path produced this outcome.
    pub source: TransitionSource,
}

/// Host adapter that evaluates workflow transitions through the WASM decider when a module
/// is available, falling back to the native decider otherwise.
pub struct WorkflowTransition {
    module: Option<WasmDeciderModule>,
}

impl WorkflowTransition {
    /// Builds a native-only adapter (no WASM module loaded).
    pub fn native() -> Self {
        Self { module: None }
    }

    /// Builds an adapter that prefers the given WASM module and falls back to native.
    pub fn with_wasm(module: WasmDeciderModule) -> Self {
        Self { module: Some(module) }
    }

    /// Evaluates one transition command against `state`.
    ///
    /// A domain rejection is returned as [`WorkflowTransitionError::Rejected`]. A WASM fault
    /// falls back to the native decider; the fallback's own outcome (including its domain
    /// rejection) is what the caller sees.
    pub fn decide(
        &self,
        state: &WorkflowState,
        command: &AdvanceWorkflow,
    ) -> Result<TransitionOutcome, WorkflowTransitionError> {
        if let Some(module) = &self.module
            && let Some(events) = wasm_decide(module, state, command)?
        {
            return Ok(TransitionOutcome {
                events,
                source: TransitionSource::Wasm,
            });
        }
        let events = native_decide(state, command)?;
        Ok(TransitionOutcome {
            events,
            source: TransitionSource::Native,
        })
    }
}

impl Default for WorkflowTransition {
    fn default() -> Self {
        Self::native()
    }
}

/// Evaluates a command through the native [`AdvanceWorkflow`] decider.
fn native_decide(state: &WorkflowState, command: &AdvanceWorkflow) -> Result<Vec<WorkflowEvent>, WorkflowDecideError> {
    let (_, events) =
        evaluate_decision::<AdvanceWorkflow>(state.clone(), command).map_err(|failure| match failure {
            trogon_decider::DecisionError::Decide(error) | trogon_decider::DecisionError::Evolve(error) => error,
        })?;
    Ok(events.into_vec())
}

/// Evaluates a command through the WASM module.
///
/// Returns `Ok(None)` when the guest faulted (so the caller falls back to native). A guest
/// domain rejection is decoded back into [`WorkflowDecideError`] and returned as `Err`.
fn wasm_decide(
    module: &WasmDeciderModule,
    state: &WorkflowState,
    command: &AdvanceWorkflow,
) -> Result<Option<Vec<WorkflowEvent>>, WorkflowTransitionError> {
    let snapshot = encode_state_snapshot(state);
    let envelope = CommandEnvelope {
        type_: ADVANCE_WORKFLOW_TYPE_URL.to_string(),
        payload: encode_command(command)?,
    };
    match module.decide_from_snapshot(&snapshot, &envelope) {
        Ok(envelopes) => Ok(Some(decode_events(&envelopes)?)),
        Err(StatelessDecisionError::Rejected(detail) | StatelessDecisionError::Faulted(detail)) => {
            Err(WorkflowTransitionError::Rejected(decode_domain_error(&detail)))
        }
        // A guest fault (trap, deadline, empty decision, evolve failure) falls back to native.
        Err(_) => Ok(None),
    }
}

fn encode_command(command: &AdvanceWorkflow) -> Result<Vec<u8>, WorkflowTransitionError> {
    // The guest decodes the command envelope payload as its `buffa::Message`, which for
    // `AdvanceWorkflow` carries JSON bytes.
    Ok(buffa::Message::encode_to_vec(command))
}

fn decode_events(envelopes: &[AnyEnvelope]) -> Result<Vec<WorkflowEvent>, WorkflowTransitionError> {
    let mut events = Vec::with_capacity(envelopes.len());
    for envelope in envelopes {
        let event = WorkflowEvent::decode(EventData::new(&envelope.type_, &envelope.payload))
            .map_err(|error| WorkflowTransitionError::Wasm(error.to_string()))?
            .into_decoded()
            .ok_or_else(|| {
                WorkflowTransitionError::Wasm(format!("unrecognized workflow event type {}", envelope.type_))
            })?;
        events.push(event);
    }
    Ok(events)
}

fn decode_domain_error(detail: &GuestDomainError) -> WorkflowDecideError {
    // The guest projects a business rejection as code `"rejected"` with the `Display` of the
    // original [`WorkflowDecideError`] as its message; the domain's own `code()` projection
    // is also accepted so a guest that reports it reconstructs the same variant.
    match detail.code.as_str() {
        "output-too-large" => WorkflowDecideError::OutputTooLarge,
        "step-budget-exceeded" => WorkflowDecideError::StepBudgetExceeded,
        "repeat-limit-exhausted" => WorkflowDecideError::RepeatLimitExhausted(extract_id(&detail.message)),
        "invalid-command" => WorkflowDecideError::EmptyCommand,
        "invalid-event" => WorkflowDecideError::InvalidEvent(detail.message.clone()),
        "invalid-template" => decode_template_rejection(&detail.message),
        "rejected" => decode_rejected_message(&detail.message),
        _ => WorkflowDecideError::InvalidEvent(format!("{}: {}", detail.code, detail.message)),
    }
}

fn decode_template_rejection(message: &str) -> WorkflowDecideError {
    if let Some(binding) = message.strip_prefix("unavailable workflow binding ") {
        WorkflowDecideError::UnavailableBinding(binding.to_string())
    } else {
        WorkflowDecideError::InvalidTemplate(message.to_string())
    }
}

/// Reconstructs a [`WorkflowDecideError`] from the `Display` message the guest reported for a
/// business rejection.
fn decode_rejected_message(message: &str) -> WorkflowDecideError {
    if let Some(binding) = message.strip_prefix("unavailable workflow binding ") {
        WorkflowDecideError::UnavailableBinding(binding.to_string())
    } else if let Some(detail) = message.strip_prefix("invalid workflow template: ") {
        WorkflowDecideError::InvalidTemplate(detail.to_string())
    } else if let Some(detail) = message.strip_prefix("invalid workflow event: ") {
        WorkflowDecideError::InvalidEvent(detail.to_string())
    } else if let Some(id) = message
        .strip_prefix("repeat ")
        .and_then(|rest| rest.strip_suffix(" exhausted its iteration limit"))
    {
        WorkflowDecideError::RepeatLimitExhausted(id.to_string())
    } else if message == "step output too large" {
        WorkflowDecideError::OutputTooLarge
    } else if message.starts_with("workflow exceeds ") && message.ends_with(" static steps") {
        WorkflowDecideError::StepBudgetExceeded
    } else if message == "workflow command carried no node or output" {
        WorkflowDecideError::EmptyCommand
    } else {
        WorkflowDecideError::InvalidEvent(message.to_string())
    }
}

fn extract_id(message: &str) -> String {
    // "repeat {id} exhausted its iteration limit" -> "{id}"
    message
        .strip_prefix("repeat ")
        .and_then(|rest| rest.strip_suffix(" exhausted its iteration limit"))
        .unwrap_or(message)
        .to_string()
}

/// Encodes `state` as the versioned snapshot frame the guest session resumes from.
///
/// The guest's state is the run's decision state itself, not something derivable from the
/// journal: workflow inputs (`task`, and so on) are bound before any event exists, so an
/// event-replay reconstruction cannot carry them. The guest therefore resumes from the same
/// snapshot frame its own `session.snapshot` export produces, carrying every binding,
/// counter, and position verbatim.
fn encode_state_snapshot(state: &WorkflowState) -> Vec<u8> {
    let payload = <WorkflowState as StateSnapshot>::Payload::from(state.clone());
    let mut frame = Vec::new();
    let schema = WORKFLOW_STATE_SCHEMA_VERSION.as_bytes();
    frame.push(0x0a);
    push_varint(&mut frame, schema.len() as u64);
    frame.extend_from_slice(schema);
    let payload = buffa::Message::encode_to_vec(&payload);
    frame.push(0x12);
    push_varint(&mut frame, payload.len() as u64);
    frame.extend_from_slice(&payload);
    frame
}

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}
