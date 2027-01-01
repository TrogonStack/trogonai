//! Pure workflow decision logic, shaped for the Trogon decider boundary.
//!
//! A workflow run's control layer decides which node to enter next, what each node's prompt
//! renders to, and how a step's output feeds later bindings. None of that needs the network, a
//! process, the filesystem, or a clock, so it lives here as a [`Decider`] that runs either
//! natively inside the workflow server or compiled to a WASM component driven by the shared
//! decider host.
//!
//! The guest never sees host capabilities: the host feeds it a [`WorkflowState`] built from the
//! run's journal, hands it one command at a time, and records the events it returns. Dispatch,
//! process supervision, journal persistence, and timeouts stay native.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use trogon_decider::{
    Active, Decider, Decision, EventData, EventDecode, EventEncode, EventType, Evolve, StateSnapshot, Terminal,
    TerminalCheck, WritePrecondition,
};

/// Stable values shared by the native and WASM workflow deciders.
pub mod constants;

pub use constants::{
    ADVANCE_WORKFLOW_TYPE_URL, MAX_BYTES, MAX_STEPS, NODE_ENTERED_TYPE_URL, NODE_OUTPUT_TYPE_URL,
    REPEAT_ITERATION_TYPE_URL, WORKFLOW_MODULE, WORKFLOW_MODULE_VERSION, WORKFLOW_STATE_SCHEMA_VERSION,
};

/// A run's position in its recipe's static control tree and the bindings it has collected.
///
/// This is both the decider state and the snapshot payload: [`StateSnapshot`] names the state
/// itself as its own payload, so the wire form is the struct's `Serialize`/`Deserialize` pair and
/// nothing else. Bindings and repeat counts are `BTreeMap`s, which the guest SDK requires for
/// maps that may cross the WASM boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowState {
    /// The id of the node the run is currently parked at, empty before any node entered.
    pub current: String,
    /// Bindings by name: workflow inputs, completed producer outputs, artifact paths.
    pub bindings: BTreeMap<String, String>,
    /// The most recent completed node's output, when the next node may reference it.
    pub previous: Option<String>,
    /// How many nodes the run has entered, used to enforce the static step budget.
    pub entered: u32,
    /// Completed iteration counts keyed by node id.
    pub repeats: BTreeMap<String, u32>,
}

impl WorkflowState {
    /// Resolves a `{{name}}` binding, returning `None` when it is not bound yet.
    ///
    /// `steps.<id>.output` is the shorthand for the binding `<id>.output`.
    pub fn resolve(&self, name: &str) -> Option<&str> {
        let name = name.trim();
        match name {
            "previous.output" => self.previous.as_deref(),
            _ => self
                .bindings
                .get(
                    name.strip_prefix("steps.")
                        .and_then(|s| s.strip_suffix(".output"))
                        .unwrap_or(name),
                )
                .map(String::as_str),
        }
    }
}

/// The static shape of the recipe node being entered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    Step {
        id: String,
        agent: String,
        prompt: String,
        model: Option<String>,
        effort: Option<String>,
    },
    Approval {
        id: String,
        prompt: String,
    },
    Watch {
        id: String,
        handler: String,
    },
    Sequence {
        id: String,
    },
    Parallel {
        id: String,
    },
    Repeat {
        id: String,
        max_iterations: u32,
    },
}

impl NodeKind {
    /// The node's recipe id.
    pub fn id(&self) -> &str {
        match self {
            Self::Step { id, .. }
            | Self::Approval { id, .. }
            | Self::Watch { id, .. }
            | Self::Sequence { id }
            | Self::Parallel { id }
            | Self::Repeat { id, .. } => id,
        }
    }
}

/// A workflow run's decision command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AdvanceWorkflow {
    /// Enter a recipe node, rendering its prompt against the run's bindings.
    Enter { node: NodeKind },
    /// Record the currently entered node's output into the run's bindings.
    Record { output: String },
}

/// Events produced by the workflow decision layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowEvent {
    /// The run entered a node, carrying its rendered prompt.
    NodeEntered {
        node_id: String,
        prompt: String,
        agent: String,
        model: Option<String>,
        effort: Option<String>,
    },
    /// A node's output was recorded into the run's bindings.
    NodeOutputRecorded { node_id: String, output: String },
    /// A repeat node completed an iteration.
    RepeatIteration { node_id: String, count: u32 },
}

impl WorkflowEvent {
    fn entered(node_id: &str) -> Self {
        Self::NodeEntered {
            node_id: node_id.to_owned(),
            prompt: String::new(),
            agent: String::new(),
            model: None,
            effort: None,
        }
    }
}

/// A rejection raised by the workflow decision layer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowDecideError {
    /// A referenced binding has not been produced yet.
    #[error("unavailable workflow binding {0}")]
    UnavailableBinding(String),
    /// A template could not be rendered: unclosed or too large.
    #[error("invalid workflow template: {0}")]
    InvalidTemplate(String),
    /// A step's output exceeded the byte budget.
    #[error("step output too large")]
    OutputTooLarge,
    /// The workflow exceeded its static step budget.
    #[error("workflow exceeds {MAX_STEPS} static steps")]
    StepBudgetExceeded,
    /// A repeat node exceeded its iteration limit.
    #[error("repeat {0} exhausted its iteration limit")]
    RepeatLimitExhausted(String),
    /// A recorded event carried a node id that does not match the run's position.
    #[error("invalid workflow event: {0}")]
    InvalidEvent(String),
}

impl WorkflowDecideError {
    /// Stable, machine-readable rejection code surfaced across the WASM boundary.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnavailableBinding(_) | Self::InvalidTemplate(_) => "invalid-template",
            Self::OutputTooLarge => "output-too-large",
            Self::StepBudgetExceeded => "step-budget-exceeded",
            Self::RepeatLimitExhausted(_) => "repeat-limit-exhausted",
            Self::InvalidEvent(_) => "invalid-event",
        }
    }
}

impl Evolve<WorkflowEvent> for WorkflowState {
    type Error = WorkflowDecideError;

    fn evolve(self, event: &WorkflowEvent) -> Result<Self, Self::Error> {
        let mut next = self;
        match event {
            WorkflowEvent::NodeEntered { node_id, prompt, .. } => {
                if next.entered >= MAX_STEPS as u32 {
                    return Err(WorkflowDecideError::StepBudgetExceeded);
                }
                next.entered += 1;
                next.current.clone_from(node_id);
                next.previous = None;
                if !prompt.is_empty() {
                    next.bindings.insert(format!("{node_id}.prompt"), prompt.clone());
                }
            }
            WorkflowEvent::NodeOutputRecorded { node_id, output } => {
                if node_id != &next.current {
                    return Err(WorkflowDecideError::InvalidEvent(format!(
                        "output recorded for {node_id}, but the run is at {}",
                        next.current
                    )));
                }
                if output.len() > MAX_BYTES {
                    return Err(WorkflowDecideError::OutputTooLarge);
                }
                next.previous = Some(output.clone());
                next.bindings.insert(format!("{node_id}.output"), output.clone());
            }
            WorkflowEvent::RepeatIteration { node_id, count } => {
                next.repeats.insert(node_id.clone(), *count);
            }
        }
        Ok(next)
    }
}

impl AsRef<WorkflowState> for WorkflowState {
    fn as_ref(&self) -> &WorkflowState {
        self
    }
}

impl StateSnapshot for WorkflowState {
    type Payload = WorkflowState;
}

impl Terminal for WorkflowState {
    type Reason = std::convert::Infallible;

    fn terminal_reason(_: TerminalCheck<Self>) -> Option<Self::Reason> {
        // A run stays open: every node decision is enforced by the step and repeat budgets.
        None
    }
}

/// Error raised while encoding or decoding workflow wire payloads.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("workflow codec error: {0}")]
pub struct WorkflowCodecError(pub String);

fn encode_json<T: Serialize>(value: &T) -> Result<Vec<u8>, WorkflowCodecError> {
    serde_json::to_vec(value).map_err(|error| WorkflowCodecError(error.to_string()))
}

fn decode_json<T: for<'de> Deserialize<'de>>(payload: &[u8]) -> Result<T, WorkflowCodecError> {
    serde_json::from_slice(payload).map_err(|error| WorkflowCodecError(error.to_string()))
}

/// The guest SDK persists a snapshot payload through [`buffa::Message`]. Workflow payloads are
/// JSON, so the message is a single length-delimited field holding the JSON bytes.
fn message_size<T: Serialize>(value: &T) -> u32 {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    u32::try_from(bytes.len() + 8).unwrap_or(u32::MAX)
}

fn message_write<T: Serialize>(value: &T, buf: &mut impl buffa::EncodeSink) {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    buf.put_slice(&[0x0a]);
    let mut remaining = bytes.len();
    loop {
        let byte = u8::try_from(remaining & 0x7f).unwrap_or(0x7f);
        remaining >>= 7;
        buf.put_slice(&[if remaining == 0 { byte } else { byte | 0x80 }]);
        if remaining == 0 {
            break;
        }
    }
    buf.put_slice(&bytes);
}

fn message_merge<T: Default + DeserializeOwned>(this: &mut T, buf: &mut impl buffa::bytes::Buf) {
    let bytes = buf.copy_to_bytes(buf.remaining());
    if let Ok(value) = serde_json::from_slice(&bytes) {
        *this = value;
    }
}

impl Default for AdvanceWorkflow {
    fn default() -> Self {
        Self::Record { output: String::new() }
    }
}

buffa::impl_default_instance!(AdvanceWorkflow);

impl buffa::Message for AdvanceWorkflow {
    fn compute_size(&self, _cache: &mut buffa::SizeCache) -> u32 {
        message_size(self)
    }

    fn write_to(&self, _cache: &mut buffa::SizeCache, buf: &mut impl buffa::EncodeSink) {
        message_write(self, buf);
    }

    fn merge_field(
        &mut self,
        _tag: buffa::encoding::Tag,
        buf: &mut impl buffa::bytes::Buf,
        _ctx: buffa::DecodeContext<'_>,
    ) -> Result<(), buffa::DecodeError> {
        message_merge(self, buf);
        Ok(())
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

buffa::impl_default_instance!(WorkflowState);

impl buffa::Message for WorkflowState {
    fn compute_size(&self, _cache: &mut buffa::SizeCache) -> u32 {
        message_size(self)
    }

    fn write_to(&self, _cache: &mut buffa::SizeCache, buf: &mut impl buffa::EncodeSink) {
        message_write(self, buf);
    }

    fn merge_field(
        &mut self,
        _tag: buffa::encoding::Tag,
        buf: &mut impl buffa::bytes::Buf,
        _ctx: buffa::DecodeContext<'_>,
    ) -> Result<(), buffa::DecodeError> {
        message_merge(self, buf);
        Ok(())
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

impl EventEncode for WorkflowEvent {
    type Error = WorkflowCodecError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        encode_json(self)
    }
}

impl EventType for WorkflowEvent {
    type Error = WorkflowCodecError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::NodeEntered { .. } => NODE_ENTERED_TYPE_URL,
            Self::NodeOutputRecorded { .. } => NODE_OUTPUT_TYPE_URL,
            Self::RepeatIteration { .. } => REPEAT_ITERATION_TYPE_URL,
        })
    }
}

impl EventDecode for WorkflowEvent {
    type Error = WorkflowCodecError;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        match event.event_type {
            NODE_ENTERED_TYPE_URL | NODE_OUTPUT_TYPE_URL | REPEAT_ITERATION_TYPE_URL => {
                Ok(Some(decode_json(event.payload)?))
            }
            _ => Ok(None),
        }
    }
}

/// Renders `{{name}}` placeholders from the run's bindings, rejecting unclosed placeholders,
/// unbound names, and output over [`MAX_BYTES`].
fn render(state: &WorkflowState, template: &str) -> Result<String, WorkflowDecideError> {
    let too_large = || WorkflowDecideError::InvalidTemplate("template too large".into());
    let mut rendered = String::new();
    let mut rest = template;
    while let Some((prefix, tail)) = rest.split_once("{{") {
        let Some((name, suffix)) = tail.split_once("}}") else {
            return Err(WorkflowDecideError::InvalidTemplate(
                "unclosed workflow template".into(),
            ));
        };
        let value = state
            .resolve(name)
            .ok_or_else(|| WorkflowDecideError::UnavailableBinding(name.trim().to_owned()))?;
        if rendered.len() + prefix.len() + value.len() > MAX_BYTES {
            return Err(too_large());
        }
        rendered.push_str(prefix);
        rendered.push_str(value);
        rest = suffix;
    }
    if rendered.len() + rest.len() > MAX_BYTES {
        return Err(too_large());
    }
    rendered.push_str(rest);
    Ok(rendered)
}

impl Decider for AdvanceWorkflow {
    type StreamId = str;
    type State = WorkflowState;
    type Event = WorkflowEvent;
    type DecideError = WorkflowDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        WORKFLOW_MODULE
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match command {
            Self::Record { output } => {
                if output.len() > MAX_BYTES {
                    return Err(WorkflowDecideError::OutputTooLarge);
                }
                Ok(Decision::event(WorkflowEvent::NodeOutputRecorded {
                    node_id: state.current.clone(),
                    output: output.clone(),
                }))
            }
            Self::Enter { node } => match node {
                NodeKind::Step {
                    id,
                    agent,
                    prompt,
                    model,
                    effort,
                } => Ok(Decision::event(WorkflowEvent::NodeEntered {
                    node_id: id.clone(),
                    prompt: render(&state, prompt)?,
                    agent: agent.clone(),
                    model: model.clone(),
                    effort: effort.clone(),
                })),
                NodeKind::Approval { id, prompt } => Ok(Decision::event(WorkflowEvent::NodeEntered {
                    node_id: id.clone(),
                    prompt: render(&state, prompt)?,
                    agent: String::new(),
                    model: None,
                    effort: None,
                })),
                NodeKind::Watch { id, .. } | NodeKind::Sequence { id } | NodeKind::Parallel { id } => {
                    Ok(Decision::event(WorkflowEvent::entered(id)))
                }
                NodeKind::Repeat { id, max_iterations } => {
                    let completed = state.repeats.get(id).copied().unwrap_or(0);
                    if completed >= *max_iterations {
                        return Err(WorkflowDecideError::RepeatLimitExhausted(id.clone()));
                    }
                    let events = trogon_decider::Events::from_vec(vec![
                        WorkflowEvent::entered(id),
                        WorkflowEvent::RepeatIteration {
                            node_id: id.clone(),
                            count: completed + 1,
                        },
                    ])
                    .ok_or_else(|| WorkflowDecideError::InvalidEvent("empty repeat decision".into()))?;
                    Ok(Decision::events(events))
                }
            },
        }
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
