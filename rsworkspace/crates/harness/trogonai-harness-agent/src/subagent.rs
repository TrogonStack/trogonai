//! Running one subagent command, and recognizing one that already ran.
//!
//! The search is deliberately suspicious. A record only counts as proof that an
//! invocation ran if everything about it is exactly what the runtime writes: one call
//! under that identifier, dispatched locally, naming this tool, answered by one
//! result nothing else produced, whose body is the outcome shape and whose
//! operation identity the runtime itself issued for that identifier. Anything else is
//! [`SubagentIdentity::Corrupt`], and a corrupt record refuses the call rather
//! than reissuing an identity that would then exist twice.
//!
//! What manages children is phase 5's, so it is a seam here: [`SubagentHost`]
//! names what this file needs of it and nothing more, and the command language
//! stays an associated type so that the language can be defined where it is
//! spoken.

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::Clock;
use trogonai_harness_permissions::RootUserContext;
use trogonai_harness_types::{
    BoundOperationId, ConversationLanguage, HistoryTurn, Message, ModelId, OperationAuthority, OperationSource,
    PersistedToolResult, PersistedToolStatus, Provenance, ReasoningEffort, SubagentId, ToolCall, ToolCallId,
    UnixMillis,
};

use crate::constants::NOT_OK_MARKER;
pub use crate::constants::SUBAGENT_TOOL_NAME;

/// Why a subagent host could not answer.
///
/// What it can do is say so, so the sentence survives.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the subagent host could not answer: {0}")]
pub struct SubagentHostError(pub String);

impl SubagentHostError {
    /// Reports a host that could not answer.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

/// What a subagent command needs of whatever is managing children.
///
/// The implementor runs children, which is a later phase's work, so this is
/// only the part a tool call reaches: may this caller ask for this, is this
/// question one that changes nothing, what epoch is this invocation running
/// under, and then run it.
pub trait SubagentHost {
    /// The command language this host speaks.
    ///
    /// A command is parsed from the tool call's arguments by whoever built it
    /// and travels through here untouched, so nothing in this file needs to
    /// know its shape.
    type Command;

    /// Whether the caller's permission mode admits the command.
    ///
    /// # Errors
    ///
    /// When the host cannot decide, which is reported to the model as a
    /// retryable failure rather than as a refusal.
    fn admit_model_command(
        &self,
        command: &Self::Command,
        caller: &SubagentId,
        mode: PermissionMode,
    ) -> Result<bool, SubagentHostError>;

    /// Whether the command only reads what already exists.
    ///
    /// An inspection starts nothing, so it needs no issued identity and no
    /// search for one it might be replaying.
    fn is_inspection(&self, command: &Self::Command) -> bool;

    /// Issues the epoch this invocation runs under.
    ///
    /// # Errors
    ///
    /// When the host cannot issue one.
    fn issue_operation_identity(
        &self,
        invocation_id: &ToolCallId,
        source: OperationSource,
    ) -> Result<u64, SubagentHostError>;

    /// Runs the command and answers with the body the model is shown.
    ///
    /// # Errors
    ///
    /// When the host could not run it.
    fn execute(&self, command: &Self::Command, run: &SubagentRun<'_>) -> Result<String, SubagentHostError>;
}

/// What a child starts from when the request does not say.
#[derive(Debug, Clone)]
pub struct SubagentDefaults<'a> {
    /// The model to run.
    pub model: &'a ModelId,
    /// How hard it is asked to think.
    pub effort: ReasoningEffort,
    /// Whether the fast route is preferred.
    pub fast_mode: bool,
    /// Premium latency choice inherited from the parent.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierPreference,
    /// The language the conversation is being held in.
    pub conversation_language: &'a ConversationLanguage,
}

/// One admitted command, and everything running it depends on.
#[derive(Debug, Clone)]
pub struct SubagentRun<'a> {
    /// Who asked.
    pub caller: &'a SubagentId,
    /// The tool call this answers.
    pub invocation_id: &'a ToolCallId,
    /// The mode the caller is running under, which bounds the child's.
    pub parent_permission_mode: PermissionMode,
    /// What the person actually asked for, as far as it is provable.
    pub root_user_context: Option<&'a RootUserContext>,
    /// What the child starts from.
    pub defaults: SubagentDefaults<'a>,
    /// How much of the child's answer the model may be shown.
    pub max_result_bytes: usize,
    /// When the run started, absent when the machine's clock reads before the
    /// epoch.
    pub started_at: Option<UnixMillis>,
    /// Which issuance of this invocation is running.
    pub identity_epoch: u64,
}

/// Why a subagent command was refused before it produced anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubagentRejectionCode {
    /// Nothing is managing children in this process.
    HostUnavailable,
    /// The caller has no identity to run a child on behalf of.
    CallerUnavailable,
    /// The host could not answer.
    HostFailure,
    /// The command asks for more than the caller was granted.
    PermissionEscalation,
}

impl SubagentRejectionCode {
    /// The code the model is shown.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HostUnavailable => "host_unavailable",
            Self::CallerUnavailable => "caller_unavailable",
            Self::HostFailure => "host_failure",
            Self::PermissionEscalation => "permission_escalation",
        }
    }

    /// Whether asking again could answer differently.
    #[must_use]
    pub const fn retryable(self) -> bool {
        matches!(self, Self::HostFailure)
    }
}

/// A refusal, as the identity it is reported under and the reason.
///
/// Writing that document is the subagent result unit's, and it writes the same one for a
/// refusal a child produced, so the refusal travels as what it is and is rendered where every
/// other outcome is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentRejection {
    /// The identity the refusal is reported under.
    pub operation_id: String,
    /// Why the command was refused.
    pub code: SubagentRejectionCode,
}

impl SubagentRejection {
    /// Refuses under an identity.
    #[must_use]
    pub fn new(operation_id: impl Into<String>, code: SubagentRejectionCode) -> Self {
        Self {
            operation_id: operation_id.into(),
            code,
        }
    }

    /// Whether asking again could answer differently.
    #[must_use]
    pub const fn retryable(&self) -> bool {
        self.code.retryable()
    }
}

/// Whether a host's answer reports success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubagentStatus {
    /// The command was carried out.
    Success,
    /// It was not.
    Failure,
}

/// What a host answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentAnswer {
    /// Whether the body reports success.
    pub status: SubagentStatus,
    /// The body, as the host wrote it.
    pub body: String,
}

/// What running one subagent command needs beyond the command itself.
///
/// Only these fields reach this file, so only these are here.
pub struct SubagentMachine<'a, H: SubagentHost> {
    /// What manages children, absent in a process that manages none.
    pub host: Option<&'a H>,
    /// Who is asking, absent before a caller identity exists.
    pub caller: Option<&'a SubagentId>,
    /// The mode the caller is running under.
    pub permission_mode: PermissionMode,
    /// What has been said in the turn now running.
    pub current_turn_messages: &'a [Message],
    /// What was said in the turns before it.
    pub history: &'a [HistoryTurn],
    /// What the person asked for.
    pub root_user_context: Option<&'a RootUserContext>,
    /// What a child starts from.
    pub defaults: SubagentDefaults<'a>,
    /// How much of a child's answer the model may be shown.
    pub max_result_bytes: usize,
    /// What the run is timestamped against.
    pub clock: &'a dyn Clock,
}

/// What the transcript says about an invocation having already run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubagentIdentity {
    /// Nothing in the transcript claims it.
    Absent,
    /// It ran, under this epoch.
    Replay(u64),
    /// Something claims it, in a shape the runtime would not have written.
    Corrupt,
}

/// Runs one subagent command on behalf of the model.
///
/// # Errors
///
/// When the command is refused before it runs, or when the host could not run
/// it. A refusal carries the identity it is reported under, which is the
/// operation identity once one has been issued and the raw invocation
/// identifier before that.
pub fn execute_subagent_provider<H: SubagentHost>(
    machine: &SubagentMachine<'_, H>,
    command: &H::Command,
    invocation_id: &ToolCallId,
) -> Result<SubagentAnswer, SubagentRejection> {
    let refuse = |code: SubagentRejectionCode| SubagentRejection::new(invocation_id.as_str(), code);
    let host = machine
        .host
        .ok_or_else(|| refuse(SubagentRejectionCode::HostUnavailable))?;
    let caller = machine
        .caller
        .ok_or_else(|| refuse(SubagentRejectionCode::CallerUnavailable))?;

    let admitted = host
        .admit_model_command(command, caller, machine.permission_mode)
        .map_err(|_| refuse(SubagentRejectionCode::HostFailure))?;
    if !admitted {
        return Err(refuse(SubagentRejectionCode::PermissionEscalation));
    }

    let inspecting = host.is_inspection(command);
    let identity_epoch = if inspecting {
        0
    } else {
        match persisted_identity(machine.current_turn_messages, machine.history, invocation_id) {
            SubagentIdentity::Absent => host
                .issue_operation_identity(invocation_id, OperationSource::Model)
                .map_err(|_| refuse(SubagentRejectionCode::HostFailure))?,
            SubagentIdentity::Replay(epoch) => epoch,
            SubagentIdentity::Corrupt => {
                return Err(refuse(SubagentRejectionCode::HostFailure));
            }
        }
    };

    let run = SubagentRun {
        caller,
        invocation_id,
        parent_permission_mode: machine.permission_mode,
        root_user_context: machine.root_user_context,
        defaults: machine.defaults.clone(),
        max_result_bytes: machine.max_result_bytes,
        started_at: UnixMillis::from_system_time(machine.clock.now()),
        identity_epoch,
    };
    match host.execute(command, &run) {
        Ok(body) => Ok(SubagentAnswer {
            status: if body.contains(NOT_OK_MARKER) {
                SubagentStatus::Failure
            } else {
                SubagentStatus::Success
            },
            body,
        }),
        Err(_) => {
            let operation_id = if inspecting {
                invocation_id.as_str().to_owned()
            } else {
                BoundOperationId::issued(invocation_id.as_str(), OperationSource::Model, identity_epoch).to_string()
            };
            Err(SubagentRejection::new(operation_id, SubagentRejectionCode::HostFailure))
        }
    }
}

/// What the whole transcript says about an invocation having already run.
///
/// The turn now running is searched first and answers on its own if it says
/// anything, because a record there is newer than any record behind it.
#[must_use]
pub fn persisted_identity(
    current_turn_messages: &[Message],
    history: &[HistoryTurn],
    invocation_id: &ToolCallId,
) -> SubagentIdentity {
    match current_turn_identity(current_turn_messages, invocation_id) {
        SubagentIdentity::Absent => {}
        answered => return answered,
    }

    for turn in history.iter().rev() {
        let Some(execution) = turn.execution() else {
            continue;
        };
        for step in execution.tool_steps.iter().rev() {
            let Some(call) = step.tool_calls.iter().rev().find(|call| call.id == *invocation_id) else {
                continue;
            };
            let claims = step
                .tool_calls
                .iter()
                .filter(|candidate| candidate.id == *invocation_id)
                .count();
            if claims != 1 || !canonical_subagent_call(call) {
                return SubagentIdentity::Corrupt;
            }
            let Some(result) = canonical_persisted_result(&step.tool_results, invocation_id) else {
                return SubagentIdentity::Corrupt;
            };
            return match persisted_epoch(&result.output, result.status, invocation_id) {
                Some(epoch) => SubagentIdentity::Replay(epoch),
                None => SubagentIdentity::Corrupt,
            };
        }
    }
    SubagentIdentity::Absent
}

/// What the turn now running says about an invocation having already run.
///
/// A result here is the [`Message::ToolResult`] variant, which always has the first two and
/// cannot have the last three, so those refusals have nowhere left to fire.
#[must_use]
pub fn current_turn_identity(messages: &[Message], invocation_id: &ToolCallId) -> SubagentIdentity {
    for (index, message) in messages.iter().enumerate().rev() {
        let Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            status,
            ..
        } = message
        else {
            continue;
        };
        if tool_call_id != invocation_id {
            continue;
        }
        let Some(call) = canonical_current_turn_call(messages, index, invocation_id) else {
            return SubagentIdentity::Corrupt;
        };
        if !canonical_subagent_call(call) || tool_name.as_str() != SUBAGENT_TOOL_NAME {
            return SubagentIdentity::Corrupt;
        }
        return match persisted_epoch(content, PersistedToolStatus::from(*status), invocation_id) {
            Some(epoch) => SubagentIdentity::Replay(epoch),
            None => SubagentIdentity::Corrupt,
        };
    }
    SubagentIdentity::Absent
}

/// The one call in the turn now running that a result answers.
///
/// The result must sit in the unbroken run of results that follows one
/// assistant message, that message must have requested the call exactly once,
/// and the run must answer it exactly once. Anything else is a transcript two
/// readers would disagree about.
fn canonical_current_turn_call<'a>(
    messages: &'a [Message],
    result_index: usize,
    invocation_id: &ToolCallId,
) -> Option<&'a ToolCall> {
    let mut assistant_index = result_index;
    while assistant_index != 0 {
        assistant_index -= 1;
        match &messages[assistant_index] {
            Message::ToolResult { .. }
            | Message::ContextNote { .. }
            | Message::ContextSnapshot { .. }
            | Message::ExternalObservation { .. } => continue,
            Message::Assistant { .. } => break,
            Message::System { .. } | Message::User { .. } | Message::PermissionFeedback { .. } => {
                return None;
            }
        }
    }
    let Message::Assistant { tool_calls, .. } = &messages[assistant_index] else {
        return None;
    };

    let mut matching_call = None;
    for call in tool_calls {
        if call.id != *invocation_id {
            continue;
        }
        if matching_call.is_some() {
            return None;
        }
        matching_call = Some(call);
    }

    let mut matching_results = 0usize;
    for message in &messages[assistant_index + 1..] {
        let Message::ToolResult { tool_call_id, .. } = message else {
            break;
        };
        if tool_call_id == invocation_id {
            matching_results += 1;
        }
    }
    if matching_results != 1 {
        return None;
    }
    matching_call
}

/// Whether a call is one the runtime itself dispatched for this tool.
///
/// A call whose identity was malformed never becomes a value here: the gateway raises it as a
/// fault while the stream is still open, so the check has nothing left to reject.
fn canonical_subagent_call(call: &ToolCall) -> bool {
    call.name.as_str() == SUBAGENT_TOOL_NAME && call.arguments_are_wellformed() && call.provenance == Provenance::Local
}

/// The one recorded result that answers a call.
fn canonical_persisted_result<'a>(
    results: &'a [PersistedToolResult],
    call_id: &ToolCallId,
) -> Option<&'a PersistedToolResult> {
    let mut matching = None;
    for result in results {
        if result.call != *call_id {
            continue;
        }
        if matching.is_some() || result.tool_name.as_str() != SUBAGENT_TOOL_NAME || result.provider_native {
            return None;
        }
        matching = Some(result);
    }
    matching
}

/// The epoch a recorded body proves an invocation ran under.
///
/// Every field of the outcome shape is checked, not just the identity. A body
/// that is missing one, or spells one as something the shape cannot mean, was
/// not written by what writes these, and an identity read out of it would be an
/// identity read out of somebody else's document.
fn persisted_epoch(output: &str, status: PersistedToolStatus, invocation_id: &ToolCallId) -> Option<u64> {
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_str::<serde_json::Value>(output) else {
        return None;
    };

    let reported = if fields.get("ok")?.as_bool()? {
        PersistedToolStatus::Success
    } else {
        PersistedToolStatus::Failure
    };
    if status != reported {
        return None;
    }

    let operation_id = fields.get("operation_id")?.as_str()?;
    if !is_optional_string(fields.get("child_id")?) {
        return None;
    }
    if fields.get("status")?.as_str()?.is_empty() {
        return None;
    }
    if !is_optional_string(fields.get("error_code")?) {
        return None;
    }
    fields.get("retryable")?.as_bool()?;
    if !matches!(
        fields.get("requested")?,
        serde_json::Value::Null | serde_json::Value::Object(_)
    ) {
        return None;
    }
    if !is_optional_string(fields.get("cursor")?) {
        return None;
    }

    let identity = BoundOperationId::parse(operation_id)?;
    if identity.source() != OperationSource::Model
        || identity.authority() != OperationAuthority::Manager
        || identity.epoch() == 0
        || !identity.matches_invocation(invocation_id.as_str())
    {
        return None;
    }
    Some(identity.epoch())
}

/// Whether a field is a string or is absent as a null.
fn is_optional_string(value: &serde_json::Value) -> bool {
    matches!(value, serde_json::Value::Null | serde_json::Value::String(_))
}

#[cfg(test)]
mod tests;
