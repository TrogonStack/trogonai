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

use serde::{Deserialize, Serialize};
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, StateSnapshot,
    WritePrecondition,
};

/// Module name reported to the decider host.
pub const WORKFLOW_MODULE: &str = "workflow.runs";
/// Module version reported to the decider host.
pub const WORKFLOW_MODULE_VERSION: &str = "0.1.0";
/// State schema version the WIT session snapshot frame carries.
pub const WORKFLOW_STATE_SCHEMA_VERSION: &str = "workflow.runs.state/v1";

/// Persistent type URL of the workflow decision command.
pub const ADVANCE_WORKFLOW_TYPE_URL: &str = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.AdvanceWorkflow";
/// Persistent type URL of the node-entered event.
pub const NODE_ENTERED_TYPE_URL: &str = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.NodeEntered";
/// Persistent type URL of the node-output-recorded event.
pub const NODE_OUTPUT_TYPE_URL: &str = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.NodeOutputRecorded";
/// Persistent type URL of the repeat-iteration event.
pub const REPEAT_ITERATION_TYPE_URL: &str = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.RepeatIteration";

/// Byte budget for a rendered template or a recorded output, matching the native runner.
pub const MAX_BYTES: usize = 1024 * 1024;
/// Static step budget for one run, matching the native runner.
pub const MAX_STEPS: usize = 50;

/// A run's position in its recipe's static control tree and the bindings it has collected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowState {
    /// The id of the node the run is currently parked at, empty before any node entered.
    pub current: String,
    /// Bindings by name: workflow inputs, completed producer outputs, artifact paths.
    pub bindings: Vec<Binding>,
    /// The most recent completed node's output, when the next node may reference it.
    pub previous: Option<String>,
    /// How many nodes the run has entered, used to enforce the static step budget.
    pub entered: u32,
    /// Completed iteration counts keyed by node id.
    pub repeats: Vec<RepeatCount>,
}

/// One named workflow binding.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub name: String,
    pub value: String,
}

/// How many iterations a repeat node has completed so far.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepeatCount {
    pub id: String,
    pub count: u32,
}

impl WorkflowState {
    /// Resolves a `{{name}}` binding, returning `None` when it is not bound yet.
    pub fn resolve(&self, name: &str) -> Option<&str> {
        let name = name.trim();
        match name {
            "previous.output" => self.previous.as_deref(),
            _ => {
                let key = name
                    .strip_prefix("steps.")
                    .filter(|s| s.ends_with(".output"))
                    .unwrap_or(name);
                self.bindings
                    .iter()
                    .find(|binding| binding.name == key)
                    .map(|binding| binding.value.as_str())
            }
        }
    }

    fn set_binding(&mut self, name: String, value: String) {
        if let Some(existing) = self.bindings.iter_mut().find(|binding| binding.name == name) {
            existing.value = value;
        } else {
            self.bindings.push(Binding { name, value });
        }
    }

    fn repeat_count(&self, id: &str) -> u32 {
        self.repeats
            .iter()
            .find(|count| count.id == id)
            .map(|count| count.count)
            .unwrap_or(0)
    }

    fn set_repeat_count(&mut self, id: String, count: u32) {
        if let Some(existing) = self.repeats.iter_mut().find(|repeat| repeat.id == id) {
            existing.count = count;
        } else {
            self.repeats.push(RepeatCount { id, count });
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvanceWorkflow {
    /// The node being entered, when the command enters one.
    pub node: Option<NodeKind>,
    /// A completed node's output, when the command records one for the entered node.
    pub output: Option<String>,
}

impl AdvanceWorkflow {
    /// Builds the command that enters `node`.
    pub fn enter(node: NodeKind) -> Self {
        Self {
            node: Some(node),
            output: None,
        }
    }

    /// Builds the command that records `output` for the node currently entered.
    pub fn record(output: String) -> Self {
        Self {
            node: None,
            output: Some(output),
        }
    }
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
    /// A command carried neither a node nor an output.
    #[error("workflow command carried no node or output")]
    EmptyCommand,
    /// An event failed to fold into state.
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
            Self::EmptyCommand => "invalid-command",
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
                next.current = node_id.clone();
                next.previous = None;
                if !prompt.is_empty() {
                    next.set_binding(format!("{node_id}.prompt"), prompt.clone());
                }
            }
            WorkflowEvent::NodeOutputRecorded { node_id, output } => {
                if output.len() > MAX_BYTES {
                    return Err(WorkflowDecideError::OutputTooLarge);
                }
                next.previous = Some(output.clone());
                next.set_binding(format!("{node_id}.output"), output.clone());
            }
            WorkflowEvent::RepeatIteration { node_id, count } => {
                next.set_repeat_count(node_id.clone(), *count);
            }
        }
        Ok(next)
    }
}

/// Snapshot payload encoded in the WIT session's snapshot frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStatePayload {
    pub current: String,
    pub bindings: Vec<Binding>,
    pub previous: Option<String>,
    pub entered: u32,
    pub repeats: Vec<RepeatCount>,
}

/// Protobuf field number carrying the JSON-encoded `AdvanceWorkflow` payload.
///
/// `AdvanceWorkflow` is not proto-backed: its wire form is a single length-delimited
/// field whose bytes are the JSON document. The field header is required so the
/// generic `buffa::Message::decode_from_slice` loop (used by the WASM guest bridge)
/// parses it as a field instead of mistaking the first JSON byte for a tag.
const ADVANCE_WORKFLOW_JSON_FIELD: u32 = 1;

/// Size of one length-delimited JSON field carrying `encoded_len` payload bytes.
fn json_field_size(encoded_len: usize) -> u32 {
    // Field number 1 is a single-byte tag; the length prefix is a varint.
    let len_varint = buffa::encoding::varint_len(encoded_len as u64);
    u32::try_from(1usize + len_varint + encoded_len).unwrap_or(u32::MAX)
}

buffa::impl_default_instance!(AdvanceWorkflow);

impl buffa::Message for AdvanceWorkflow {
    fn compute_size(&self, _cache: &mut buffa::SizeCache) -> u32 {
        let encoded = serde_json::to_vec(self).unwrap_or_default();
        json_field_size(encoded.len())
    }

    fn write_to(&self, _cache: &mut buffa::SizeCache, buf: &mut impl buffa::EncodeSink) {
        let encoded = serde_json::to_vec(self).unwrap_or_default();
        buffa::types::put_len_delimited_header(ADVANCE_WORKFLOW_JSON_FIELD, encoded.len() as u64, buf);
        buf.put_slice(&encoded);
    }

    fn merge_field(
        &mut self,
        tag: buffa::encoding::Tag,
        buf: &mut impl buffa::bytes::Buf,
        ctx: buffa::DecodeContext<'_>,
    ) -> Result<(), buffa::DecodeError> {
        match tag.field_number() {
            ADVANCE_WORKFLOW_JSON_FIELD => {
                buffa::encoding::check_wire_type(tag, buffa::encoding::WireType::LengthDelimited)?;
                let mut bytes = Vec::new();
                buffa::types::merge_bytes(&mut bytes, buf)?;
                *self = serde_json::from_slice(&bytes).map_err(|_| buffa::DecodeError::InvalidUtf8)?;
            }
            _ => buffa::encoding::skip_field_depth(tag, buf, ctx.depth())?,
        }
        Ok(())
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

buffa::impl_default_instance!(WorkflowStatePayload);

impl AsRef<WorkflowStatePayload> for WorkflowStatePayload {
    fn as_ref(&self) -> &WorkflowStatePayload {
        self
    }
}

/// Protobuf field number carrying the JSON-encoded `WorkflowStatePayload` payload.
const WORKFLOW_STATE_JSON_FIELD: u32 = 1;

impl buffa::Message for WorkflowStatePayload {
    fn compute_size(&self, _cache: &mut buffa::SizeCache) -> u32 {
        let encoded = serde_json::to_vec(self).unwrap_or_default();
        json_field_size(encoded.len())
    }

    fn write_to(&self, _cache: &mut buffa::SizeCache, buf: &mut impl buffa::EncodeSink) {
        let encoded = serde_json::to_vec(self).unwrap_or_default();
        buffa::types::put_len_delimited_header(WORKFLOW_STATE_JSON_FIELD, encoded.len() as u64, buf);
        buf.put_slice(&encoded);
    }

    fn merge_field(
        &mut self,
        tag: buffa::encoding::Tag,
        buf: &mut impl buffa::bytes::Buf,
        ctx: buffa::DecodeContext<'_>,
    ) -> Result<(), buffa::DecodeError> {
        match tag.field_number() {
            WORKFLOW_STATE_JSON_FIELD => {
                buffa::encoding::check_wire_type(tag, buffa::encoding::WireType::LengthDelimited)?;
                let mut bytes = Vec::new();
                buffa::types::merge_bytes(&mut bytes, buf)?;
                *self = serde_json::from_slice(&bytes).map_err(|_| buffa::DecodeError::InvalidUtf8)?;
            }
            _ => buffa::encoding::skip_field_depth(tag, buf, ctx.depth())?,
        }
        Ok(())
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

impl From<WorkflowStatePayload> for WorkflowState {
    fn from(value: WorkflowStatePayload) -> Self {
        Self {
            current: value.current,
            bindings: value.bindings,
            previous: value.previous,
            entered: value.entered,
            repeats: value.repeats,
        }
    }
}

impl From<WorkflowState> for WorkflowStatePayload {
    fn from(value: WorkflowState) -> Self {
        Self {
            current: value.current,
            bindings: value.bindings,
            previous: value.previous,
            entered: value.entered,
            repeats: value.repeats,
        }
    }
}

impl AsRef<WorkflowStatePayload> for WorkflowState {
    fn as_ref(&self) -> &WorkflowStatePayload {
        unreachable!("workflow snapshots encode through WorkflowStatePayload::from")
    }
}

impl StateSnapshot for WorkflowState {
    type Payload = WorkflowStatePayload;
}

/// Error raised while encoding or decoding workflow wire payloads.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("workflow codec error: {0}")]
pub struct WorkflowCodecError(pub String);

impl WorkflowCodecError {
    fn new(error: impl std::fmt::Display) -> Self {
        Self(error.to_string())
    }
}

fn encode_json<T: Serialize>(value: &T) -> Result<Vec<u8>, WorkflowCodecError> {
    serde_json::to_vec(value).map_err(WorkflowCodecError::new)
}

fn decode_json<T: for<'de> Deserialize<'de>>(payload: &[u8]) -> Result<T, WorkflowCodecError> {
    serde_json::from_slice(payload).map_err(WorkflowCodecError::new)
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

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match event.event_type {
            NODE_ENTERED_TYPE_URL | NODE_OUTPUT_TYPE_URL | REPEAT_ITERATION_TYPE_URL => {
                Ok(EventDecodeOutcome::Decoded(decode_json(event.payload)?))
            }
            _ => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

fn render(state: &WorkflowState, mut template: &str) -> Result<String, WorkflowDecideError> {
    let mut rendered = String::new();
    while let Some((prefix, tail)) = template.split_once("{{") {
        let Some((name, suffix)) = tail.split_once("}}") else {
            return Err(WorkflowDecideError::InvalidTemplate(
                "unclosed workflow template".into(),
            ));
        };
        let value = state
            .resolve(name)
            .ok_or_else(|| WorkflowDecideError::UnavailableBinding(name.trim().to_string()))?;
        if rendered.len() + prefix.len() + value.len() > MAX_BYTES {
            return Err(WorkflowDecideError::InvalidTemplate("template too large".into()));
        }
        rendered.push_str(prefix);
        rendered.push_str(value);
        template = suffix;
    }
    if rendered.len() + template.len() > MAX_BYTES {
        return Err(WorkflowDecideError::InvalidTemplate("template too large".into()));
    }
    rendered.push_str(template);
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

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if let Some(output) = &command.output {
            if output.len() > MAX_BYTES {
                return Err(WorkflowDecideError::OutputTooLarge);
            }
            return Ok(Decision::event(WorkflowEvent::NodeOutputRecorded {
                node_id: state.current.clone(),
                output: output.clone(),
            }));
        }
        let Some(node) = &command.node else {
            return Err(WorkflowDecideError::EmptyCommand);
        };
        match node {
            NodeKind::Step {
                id,
                agent,
                prompt,
                model,
                effort,
            } => {
                let prompt = render(state, prompt)?;
                Ok(Decision::event(WorkflowEvent::NodeEntered {
                    node_id: id.clone(),
                    prompt,
                    agent: agent.clone(),
                    model: model.clone(),
                    effort: effort.clone(),
                }))
            }
            NodeKind::Approval { id, prompt } => {
                let prompt = render(state, prompt)?;
                Ok(Decision::event(WorkflowEvent::NodeEntered {
                    node_id: id.clone(),
                    prompt,
                    agent: String::new(),
                    model: None,
                    effort: None,
                }))
            }
            NodeKind::Watch { id, .. } => Ok(Decision::event(WorkflowEvent::NodeEntered {
                node_id: id.clone(),
                prompt: String::new(),
                agent: String::new(),
                model: None,
                effort: None,
            })),
            NodeKind::Repeat { id, max_iterations } => {
                let completed = state.repeat_count(id);
                if completed >= *max_iterations {
                    return Err(WorkflowDecideError::RepeatLimitExhausted(id.clone()));
                }
                let entered = WorkflowEvent::NodeEntered {
                    node_id: id.clone(),
                    prompt: String::new(),
                    agent: String::new(),
                    model: None,
                    effort: None,
                };
                let iteration = WorkflowEvent::RepeatIteration {
                    node_id: id.clone(),
                    count: completed + 1,
                };
                let events = trogon_decider::Events::from_vec(vec![entered, iteration])
                    .ok_or_else(|| WorkflowDecideError::InvalidEvent("empty repeat decision".into()))?;
                Ok(Decision::events(events))
            }
            NodeKind::Sequence { id } | NodeKind::Parallel { id } => Ok(Decision::event(WorkflowEvent::NodeEntered {
                node_id: id.clone(),
                prompt: String::new(),
                agent: String::new(),
                model: None,
                effort: None,
            })),
        }
    }
}

#[cfg(test)]
mod tests;
