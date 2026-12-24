//! Conversation messages exchanged with a provider.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::memory::ToolResultMemory;
use crate::provider::ProviderSelection;
use crate::{ToolCallId, ToolName, UnixMillis};

/// An image handed to the model alongside text.
///
/// Field order is the order the session file writes, and `snapshot_path` and
/// `snapshot_sha256` are set together or not at all: a snapshot without its
/// hash cannot be trusted for replay, and a hash without its file cannot be
/// read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    /// Position in the turn's catalog, and what a placeholder names.
    ///
    /// Zero until the turn assigns one; catalog ids start at one.
    #[serde(default)]
    pub id: usize,
    /// Path the image was read from.
    pub path: String,
    /// IANA media type, such as `image/png`.
    pub media_type: String,
    /// Where the image was copied to when the turn was snapshotted for replay.
    #[serde(default)]
    pub snapshot_path: Option<String>,
    /// Content hash of the snapshot.
    #[serde(default)]
    pub snapshot_sha256: Option<String>,
}

/// Whether a tool call's serialized arguments can be given to the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgumentIntegrity {
    /// Arguments parsed.
    Valid,
    /// Arguments are not a single complete JSON document, or repeat an object key.
    MalformedJson,
    /// Arguments are a complete JSON document, but not an object.
    ///
    /// Only a call the runtime runs itself is held to this. A tool takes named
    /// arguments, so a bare array or string parses and still cannot be handed
    /// to one.
    NonObjectJson,
}

impl ArgumentIntegrity {
    /// Classifies serialized arguments.
    ///
    /// See [`crate::json`] for why the last one is refused rather than resolved.
    #[must_use]
    pub fn classify(serialized: &str) -> Self {
        if crate::json::is_strict_document(serialized) {
            Self::Valid
        } else {
            Self::MalformedJson
        }
    }

    /// Classifies arguments that will be handed to a tool the runtime runs itself.
    ///
    /// Stricter than [`Self::classify`] by one rule: the root must be an
    /// object. A provider that executed the call already accepted whatever it
    /// was given, so nothing is gained by refusing it after the fact; a call the runtime
    /// is about to dispatch has parameters to bind, and there is nothing to
    /// bind them from.
    #[must_use]
    pub fn classify_function_input(serialized: &str) -> Self {
        match Self::classify(serialized) {
            Self::Valid => {
                if serialized.trim_start().starts_with('{') {
                    Self::Valid
                } else {
                    Self::NonObjectJson
                }
            }
            other => other,
        }
    }
}

/// Why raw tool arguments were refused as malformed JSON.
///
/// Carries positions only. The rejected bytes never leave the parse step, so a
/// diagnostic can be shown to the model and written to a transcript without
/// repeating whatever the arguments held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArgumentDiagnostic {
    failure: ArgumentFailure,
    received_bytes: usize,
}

/// The way malformed arguments failed to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgumentFailure {
    /// The input ended before the JSON value was complete.
    Truncated,
    /// Parsing stopped at the byte at `offset`.
    SyntaxError {
        /// Byte offset where parsing stopped.
        offset: usize,
    },
    /// The syntax was complete, but the value was refused, such as an object
    /// that repeats a key.
    RejectedValue,
}

impl ArgumentFailure {
    /// The stable token a reader compares against.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Truncated => "truncated",
            Self::SyntaxError { .. } => "syntax_error",
            Self::RejectedValue => "rejected_value",
        }
    }
}

impl ArgumentDiagnostic {
    /// Diagnoses raw arguments, or `None` when they are one strict document.
    #[must_use]
    pub fn of(raw: &str) -> Option<Self> {
        let failure = match crate::json::strict_document_fault(raw)? {
            crate::json::DocumentFault::Truncated => ArgumentFailure::Truncated,
            crate::json::DocumentFault::Syntax { offset } => ArgumentFailure::SyntaxError { offset },
            crate::json::DocumentFault::RejectedValue => ArgumentFailure::RejectedValue,
        };
        Some(Self {
            failure,
            received_bytes: raw.len(),
        })
    }

    /// How parsing failed.
    #[must_use]
    pub const fn failure(&self) -> ArgumentFailure {
        self.failure
    }

    /// How many bytes of arguments arrived.
    #[must_use]
    pub const fn received_bytes(&self) -> usize {
        self.received_bytes
    }

    /// Where parsing stopped, when one byte is at fault or the input ran out.
    #[must_use]
    pub const fn error_offset(&self) -> Option<usize> {
        match self.failure {
            ArgumentFailure::Truncated => Some(self.received_bytes),
            ArgumentFailure::SyntaxError { offset } => Some(offset),
            ArgumentFailure::RejectedValue => None,
        }
    }
}

/// Who executed a tool call, and what came back if it was not trogonai.
///
/// The result travels with the provenance rather than beside it. In the
/// reference these are two fields, `provenance` and `provider_result`, and
/// `authoritativeToolAdmission` exists partly to reject the combination where a
/// provider-executed call arrived without one. Here that combination does not
/// typecheck, so the rejection moves to the decoder that reads the wire, which
/// is the only place that can still see it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// The runtime dispatched the call locally.
    #[default]
    Local,
    /// The provider ran the tool server-side.
    ProviderExecuted {
        /// The result it returned.
        result: String,
    },
}

/// What a row says a call acts on, once the runtime has worked it out.
///
/// A read of saved output names a handle the person never sees. The runtime
/// finds the call that saved it, and this carries that call's label to the
/// surfaces that draw the row. It is never sent to a provider or written down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDisplayTarget(String);

impl ResolvedDisplayTarget {
    /// Wraps text that is already safe to draw.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The text a row shows.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The id a provider gave a call the runtime had to rename, and who gave it.
///
/// Some model servers number their calls per response, so a turn's second step reuses its first
/// step's ids. Only the route that issued the id is ever shown it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedCallId {
    /// The id as the provider wrote it.
    pub id: ToolCallId,
    /// The route that issued it.
    pub source: ProviderSelection,
}

/// A tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// What the runtime knows the call by: the provider's own id, unless an earlier call of the
    /// turn already used it.
    pub id: ToolCallId,
    /// Requested tool.
    pub name: ToolName,
    /// Raw serialized arguments, kept verbatim for replay fidelity.
    pub arguments_json: String,
    /// Who ran the call, carrying the upstream result when it was not trogonai.
    pub provenance: Provenance,
    /// The id this call was announced under, when the provider renamed it.
    ///
    /// A stream can open a tool input under one id and then close the call
    /// under another. Anything that already showed the call, or already wrote
    /// it down, knows it by the first id, so the first id travels with the
    /// call rather than being dropped once the second one arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisional_id: Option<ToolCallId>,
    /// The provider's id for the call, when [`Self::id`] is not it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_as: Option<IssuedCallId>,
    /// What the row names the call after, when the runtime resolved it.
    #[serde(skip)]
    pub resolved_display_target: Option<ResolvedDisplayTarget>,
}

impl ToolCall {
    /// Builds a call the runtime will dispatch itself.
    #[must_use]
    pub fn local(id: ToolCallId, name: ToolName, arguments_json: String) -> Self {
        Self {
            id,
            name,
            arguments_json,
            provenance: Provenance::Local,
            provisional_id: None,
            issued_as: None,
            resolved_display_target: None,
        }
    }

    /// Names what the row acts on.
    #[must_use]
    pub fn displayed_as(mut self, target: ResolvedDisplayTarget) -> Self {
        self.resolved_display_target = Some(target);
        self
    }

    /// Records the id this call was first announced under.
    #[must_use]
    pub fn announced_as(mut self, provisional_id: ToolCallId) -> Self {
        self.provisional_id = Some(provisional_id);
        self
    }

    /// Builds a call the provider already ran, carrying its result.
    #[must_use]
    pub fn provider_executed(id: ToolCallId, name: ToolName, arguments_json: String, result: String) -> Self {
        Self {
            id,
            name,
            arguments_json,
            provenance: Provenance::ProviderExecuted { result },
            provisional_id: None,
            issued_as: None,
            resolved_display_target: None,
        }
    }

    /// The id the provider that asked for the call knows it by, which its replay documents use.
    #[must_use]
    pub fn wire_id(&self) -> &ToolCallId {
        self.issued_as.as_ref().map_or(&self.id, |issued| &issued.id)
    }

    /// Whether the arguments are one complete JSON document.
    ///
    /// Classified on demand rather than stored. A stored verdict is a second
    /// source of truth about the same string, and the two drift the moment
    /// anyone assigns to `arguments_json`.
    #[must_use]
    pub fn argument_integrity(&self) -> ArgumentIntegrity {
        match self.provenance {
            Provenance::ProviderExecuted { .. } => ArgumentIntegrity::classify(&self.arguments_json),
            Provenance::Local => ArgumentIntegrity::classify_function_input(&self.arguments_json),
        }
    }

    /// Whether the arguments can be handed to a tool as they stand.
    #[must_use]
    pub fn arguments_are_wellformed(&self) -> bool {
        self.argument_integrity() == ArgumentIntegrity::Valid
    }

    /// The result the provider computed, for a provider-executed call.
    #[must_use]
    pub fn provider_result(&self) -> Option<&str> {
        match &self.provenance {
            Provenance::Local => None,
            Provenance::ProviderExecuted { result } => Some(result),
        }
    }
}

/// Outcome recorded for a completed tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// The tool ran and produced a result.
    Success,
    /// The tool failed.
    Error,
    /// The user or the runtime cancelled the call.
    Cancelled,
    /// A permission rule denied the call.
    Denied,
}

/// One turn in the conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    /// Host-admitted external data, distinct from instructions and model commands.
    ExternalObservation {
        /// Exact untrusted producer data and provenance.
        observation: crate::external_observation::ExternalObservation,
    },
    /// Durable capture metadata, removed before provider serialization.
    ContextSnapshot {
        /// The instruction context frozen at first admission.
        snapshot: crate::context_note::CapturedRuntimeContext,
    },
    /// Runtime-authored guidance projected onto a provider carrier.
    ContextNote {
        /// Typed provenance and admitted guidance.
        note: crate::context_note::ContextNote,
    },
    /// System instructions.
    System {
        /// Instruction text.
        content: String,
    },
    /// A user prompt.
    User {
        /// Prompt text.
        content: String,
        /// Attached images.
        #[serde(default)]
        images: Vec<ImageAttachment>,
    },
    /// What the user said when answering a permission prompt.
    ///
    /// It is a message the person wrote about one tool call rather than a prompt, so it is its
    /// own variant: nothing else can be flagged as feedback, and an ordinary prompt cannot name
    /// a call.
    PermissionFeedback {
        /// What the person said.
        content: String,
        /// The call the feedback was about, absent when it followed the last
        /// result without naming it.
        #[serde(default)]
        tool_call_id: Option<ToolCallId>,
    },
    /// A model response, optionally requesting tools.
    Assistant {
        /// Response text, absent when the model only requested tools.
        content: Option<String>,
        /// Tools the model asked to run.
        #[serde(default)]
        tool_calls: Vec<ToolCall>,
        /// The provider's own rendering of this turn, when it gave one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_replay: Option<ProviderReplay>,
        /// Whether this turn answered on its own rather than opening tool work.
        #[serde(default)]
        standalone_response: bool,
    },
    /// The result of one tool call, fed back to the model.
    ToolResult {
        /// Call this result answers.
        tool_call_id: ToolCallId,
        /// Tool that produced it.
        tool_name: ToolName,
        /// Serialized result content.
        content: String,
        /// How the call ended.
        status: ToolStatus,
        /// What is known about the result beyond the text the model was shown.
        #[serde(default)]
        memory: Option<ToolResultMemory>,
        /// When the live result was accepted, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_at: Option<UnixMillis>,
    },
}

/// The role a provider is told a message was written in.
///
/// [`Message::PermissionFeedback`] answers [`Self::User`]: the distinction it
/// draws is the runtime's, and a provider has no field for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Instructions that frame the conversation.
    System,
    /// The person.
    User,
    /// The model.
    Assistant,
    /// A tool result fed back to the model.
    Tool,
}

impl Role {
    /// The wire spelling, which is also what a trace line prints.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

impl Message {
    /// Convenience constructor for a plain user prompt.
    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
            images: Vec::new(),
        }
    }

    /// Convenience constructor for system instructions.
    #[must_use]
    pub fn system(content: impl Into<String>) -> Self {
        Self::System {
            content: content.into(),
        }
    }

    /// A model response, with the tools it asked to run.
    #[must_use]
    pub fn assistant(content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self::Assistant {
            content,
            tool_calls,
            provider_replay: None,
            standalone_response: false,
        }
    }

    /// One tool result on its way back to the model.
    #[must_use]
    pub fn tool_result(
        tool_call_id: ToolCallId,
        tool_name: ToolName,
        content: impl Into<String>,
        status: ToolStatus,
    ) -> Self {
        Self::ToolResult {
            tool_call_id,
            tool_name,
            content: content.into(),
            status,
            memory: None,
            created_at: None,
        }
    }

    /// What the person said when answering a permission prompt.
    #[must_use]
    pub fn permission_feedback(content: impl Into<String>) -> Self {
        Self::PermissionFeedback {
            content: content.into(),
            tool_call_id: None,
        }
    }

    /// The same message, said about one named call rather than the last result.
    #[must_use]
    pub fn about_call(mut self, call: ToolCallId) -> Self {
        if let Self::PermissionFeedback { tool_call_id, .. } = &mut self {
            *tool_call_id = Some(call);
        }
        self
    }

    /// The same result, remembering what its text no longer states.
    #[must_use]
    pub fn remembering(mut self, remembered: ToolResultMemory) -> Self {
        if let Self::ToolResult { memory, .. } = &mut self {
            *memory = Some(remembered);
        }
        self
    }

    /// Keeps a usable result birth time when projecting persisted history.
    #[must_use]
    pub fn created_at(mut self, at: Option<UnixMillis>) -> Self {
        if let Self::ToolResult { created_at, .. } = &mut self {
            *created_at = at.filter(|stamp| stamp.as_millis() > 0);
        }
        self
    }

    /// The role a provider is told this message was written in.
    #[must_use]
    pub const fn role(&self) -> Role {
        match self {
            Self::System { .. } => Role::System,
            Self::User { .. }
            | Self::PermissionFeedback { .. }
            | Self::ContextNote { .. }
            | Self::ContextSnapshot { .. }
            | Self::ExternalObservation { .. } => Role::User,
            Self::Assistant { .. } => Role::Assistant,
            Self::ToolResult { .. } => Role::Tool,
        }
    }

    /// The text of this message, absent only for a model turn that said nothing.
    #[must_use]
    pub fn content(&self) -> Option<&str> {
        match self {
            Self::System { content, .. }
            | Self::User { content, .. }
            | Self::PermissionFeedback { content, .. }
            | Self::ToolResult { content, .. } => Some(content),
            Self::Assistant { content, .. } => content.as_deref(),
            Self::ContextNote { note } => Some(&note.text),
            Self::ExternalObservation { observation } => Some(&observation.text),
            Self::ContextSnapshot { .. } => None,
        }
    }

    /// Whether this is the person answering a permission prompt.
    #[must_use]
    pub const fn is_permission_feedback(&self) -> bool {
        matches!(self, Self::PermissionFeedback { .. })
    }

    /// The call this message is about, for the two kinds that name one.
    #[must_use]
    pub const fn tool_call_id(&self) -> Option<&ToolCallId> {
        match self {
            Self::ToolResult { tool_call_id, .. } => Some(tool_call_id),
            Self::PermissionFeedback { tool_call_id, .. } => tool_call_id.as_ref(),
            _ => None,
        }
    }

    /// What is remembered about this tool result beyond its text.
    #[must_use]
    pub fn memory(&self) -> Option<&ToolResultMemory> {
        match self {
            Self::ToolResult { memory, .. } => memory.as_ref(),
            _ => None,
        }
    }

    /// Tool calls this message requested, empty for every other role.
    #[must_use]
    pub fn tool_calls(&self) -> &[ToolCall] {
        match self {
            Self::Assistant { tool_calls, .. } => tool_calls,
            _ => &[],
        }
    }

    /// The provider's own rendering of this turn, when it gave one.
    #[must_use]
    pub fn provider_replay(&self) -> Option<&ProviderReplay> {
        match self {
            Self::Assistant { provider_replay, .. } => provider_replay.as_ref(),
            _ => None,
        }
    }

    /// Whether this turn is worth keeping once its tool work is accounted for.
    ///
    /// A model turn that asked for no tools is ordinarily an artefact of how
    /// the step was cut, so it is dropped. These two say otherwise: one because
    /// the turn answered on its own, the other because the provider's own
    /// rendering of it would be lost with it.
    #[must_use]
    pub fn stands_on_its_own(&self) -> bool {
        match self {
            Self::Assistant {
                provider_replay,
                standalone_response,
                ..
            } => *standalone_response || provider_replay.is_some(),
            _ => false,
        }
    }
}

/// The provider's own rendering of one assistant turn, kept for replay.
///
/// Bound to the route that wrote it: parts are provider-shaped, so a turn
/// replayed to a different provider or model would be handing it a document it
/// has no grammar for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderReplay {
    /// The route that produced these parts.
    pub source: ProviderSelection,
    /// The provider's parts, verbatim.
    pub parts_json: String,
}

impl ProviderReplay {
    /// The largest replay worth carrying.
    pub const MAX_BYTES: usize = 4 * 1024 * 1024;

    /// Sets one provider message apart from the next in assistant text.
    ///
    /// Replayed text spans leave it out, so each message returns to its
    /// provider as it was said.
    pub const MESSAGE_SEPARATOR: &'static str = "\n\n";

    /// Whether these parts came from the route about to be asked.
    #[must_use]
    pub fn matches(&self, source: &ProviderSelection) -> bool {
        self.source.same_route(source)
    }
}

/// The same history as `source` is sent it: its own call ids back, other routes' replay dropped.
///
/// A call the runtime renamed goes out under the id `source` issued, in the call and in what
/// answers it, so it agrees with the replay parts beside it. Any other route is sent the
/// runtime's id, which is unique within the turn.
///
/// After a route or model change this edits what earlier requests sent, on
/// purpose. Those parts are signed for the route that produced them and the
/// route now asked would refuse them, and the change has already restarted
/// its cache, so nothing that could still be kept is lost.
///
/// Returns nothing when there is neither to do, which is the common case and
/// the one where a copy would buy nothing: the caller sends what it already holds.
#[must_use]
pub fn project_provider_replay(messages: &[Message], source: &ProviderSelection) -> Option<Vec<Message>> {
    let unchanged = messages.iter().all(|message| {
        message.provider_replay().is_none_or(|replay| replay.matches(source))
            && message.tool_calls().iter().all(|call| !issued_by(call, source))
    });
    if unchanged {
        return None;
    }
    let mut projected = messages.to_vec();
    let mut issued: HashMap<ToolCallId, ToolCallId> = HashMap::new();
    for message in &mut projected {
        match message {
            Message::Assistant {
                tool_calls,
                provider_replay,
                ..
            } => {
                provider_replay.take_if(|replay| !replay.matches(source));
                for call in tool_calls {
                    if issued_by(call, source)
                        && let Some(original) = call.issued_as.take()
                    {
                        let renamed = std::mem::replace(&mut call.id, original.id.clone());
                        issued.insert(renamed, original.id);
                    } else {
                        issued.remove(&call.id);
                    }
                }
            }
            Message::ToolResult { tool_call_id, .. }
            | Message::PermissionFeedback {
                tool_call_id: Some(tool_call_id),
                ..
            } => {
                if let Some(original) = issued.get(tool_call_id) {
                    tool_call_id.clone_from(original);
                }
            }
            _ => {}
        }
    }
    Some(projected)
}

/// Whether the runtime renamed `call` and `source` is the route that knows its first id.
fn issued_by(call: &ToolCall, source: &ProviderSelection) -> bool {
    call.issued_as
        .as_ref()
        .is_some_and(|issued| issued.source.same_route(source))
}

/// Instructions and messages a provider request is built from.
///
/// The index names where the current user message sits inside [`Self::messages`], which moves
/// when compaction replaces durable history with a handoff block.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderPromptProjection {
    /// System messages a provider may cache across steps.
    pub instructions: Vec<Message>,
    /// Conversation messages in provider order.
    pub messages: Vec<Message>,
    /// Index of the current user message inside [`Self::messages`].
    pub current_user_index: usize,
}

#[cfg(test)]
mod tests;
