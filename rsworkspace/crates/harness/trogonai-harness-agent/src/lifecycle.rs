//! The checks a tool call passes before it runs, and the hooks a turn fires.
//!
//! Preparing a call is the only checkpoint that can change the turn: it decides
//! whether a call runs at all, so it fails closed. A hook that errors, answers
//! with something unusable, or reports its own cancellation blocks the call
//! rather than letting it through, and the model is told so in a body it can
//! read.

use trogonai_harness_contracts::{
    AttentionKind, AttentionRequiredInput, ExecutionFailure, Invocation, PostTurnEndInput, PreToolUseAction,
    PreToolUseInput, PrepareRequestAction, PrepareRequestInput, Scope, SessionEndInput, SessionStartInput, StopAction,
    StopInput, TurnStartInput,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::{
    ArgumentDiagnostic, ArgumentIntegrity, Disposition, Provenance, StepId, ToolCall, ToolName, TurnId,
    TurnPresentationOutcome,
};

use crate::runtime_config::RuntimeConfig;

/// The turn was asked to stop before the checkpoint could finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the turn was cancelled before the lifecycle checkpoint finished")]
pub struct TurnCancelledError;

/// Everything a checkpoint needs in order to fire a hook.
#[derive(Clone, Copy)]
pub struct LifecycleContext<'a> {
    view: &'a HookRuntimeView,
    scope: &'a Scope,
}

impl std::fmt::Debug for LifecycleContext<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LifecycleContext")
            .field("scope", self.scope)
            .finish_non_exhaustive()
    }
}

impl<'a> LifecycleContext<'a> {
    /// Fires hooks from this handler set, attributed to this scope.
    #[must_use]
    pub const fn new(view: &'a HookRuntimeView, scope: &'a Scope) -> Self {
        Self { view, scope }
    }

    /// The handler set checkpoints dispatch through.
    #[must_use]
    pub const fn view(&self) -> &HookRuntimeView {
        self.view
    }

    /// Where these firings are attributed.
    #[must_use]
    pub const fn scope(&self) -> &Scope {
        self.scope
    }

    fn invocation(&self, turn: TurnId) -> Invocation {
        Invocation::new(self.scope.clone()).in_turn(turn)
    }

    /// A firing that belongs to the session rather than to any one turn.
    fn invocation_outside_turn(&self) -> Invocation {
        Invocation::new(self.scope.clone())
    }
}

/// What the turn had reached when it was about to finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopCheckpoint {
    /// The turn.
    pub turn: TurnId,
    /// The step that produced the candidate answer.
    pub step: StepId,
    /// What the model said.
    pub assistant_text: String,
    /// How the provider settled the turn.
    pub provider_disposition: Disposition,
    /// Whether another step is possible at all.
    pub can_continue: bool,
}

/// What the turn ended as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PostTurnEndCheckpoint {
    /// The turn.
    pub turn: TurnId,
    /// How it ended, as a surface would say it.
    pub outcome: TurnPresentationOutcome,
    /// How the provider settled it, when a provider was involved at all.
    pub provider_disposition: Option<Disposition>,
}

/// What the turn is waiting on a person for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttentionRequiredCheckpoint {
    /// The turn.
    pub turn: TurnId,
    /// What is waiting.
    pub kind: AttentionKind,
}

/// The call the turn wants to run, and where in the turn it came up.
///
/// The arguments are two identities and a call; passing them loosely is how a turn id ends up
/// in the step's place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreToolUseCheckpoint {
    /// The turn the call belongs to.
    pub turn: TurnId,
    /// The step that asked for it.
    pub step: StepId,
    /// The call itself.
    pub call: ToolCall,
}

/// Why a prepared call will not be run.
///
/// Two of these are decided elsewhere: a route that no longer exists and a call
/// that needs vision the runtime cannot provide are found by later phases, which build
/// their own refusal body. They are named here because the turn loop branches on
/// the kind, and a kind that cannot be named is a branch nobody can write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreparedToolBlockKind {
    /// The model's arguments were not one complete JSON document.
    MalformedArguments,
    /// A `PreToolUse` handler said no.
    LifecycleBlock,
    /// A `PreToolUse` handler could not answer, so the call was refused.
    LifecycleFailedClosed,
    /// The route the call needs is not available.
    RouteUnavailable,
    /// The call needs vision, which this turn cannot do.
    RequiredVision,
}

/// How a refused call is closed out on the status feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedSettlement {
    /// The arguments never parsed, so the feed closes the call on its own terms.
    MalformedArguments,
    /// The call never opened a status the feed could close, so it is only traced.
    TracedOnly,
    /// The feed closes the call as one that ran and failed.
    ShownAsFailed,
}

impl PreparedToolBlockKind {
    /// The name this kind is traced under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MalformedArguments => "malformed_arguments",
            Self::LifecycleBlock => "lifecycle_block",
            Self::LifecycleFailedClosed => "lifecycle_failed_closed",
            Self::RouteUnavailable => "route_unavailable",
            Self::RequiredVision => "required_vision",
        }
    }

    /// The event a refusal of this kind is traced as.
    #[must_use]
    pub const fn trace_event(self) -> &'static str {
        match self {
            Self::MalformedArguments => "argument_integrity_rejected",
            Self::RouteUnavailable => "route_tool_unavailable",
            Self::RequiredVision => "required_vision_tool_rejected",
            Self::LifecycleBlock | Self::LifecycleFailedClosed => "pre_tool_use_blocked",
        }
    }

    /// What the status feed does with a call refused this way.
    #[must_use]
    pub const fn settlement(self) -> BlockedSettlement {
        match self {
            Self::MalformedArguments => BlockedSettlement::MalformedArguments,
            Self::RouteUnavailable | Self::RequiredVision => BlockedSettlement::TracedOnly,
            Self::LifecycleBlock | Self::LifecycleFailedClosed => BlockedSettlement::ShownAsFailed,
        }
    }
}

/// A call that has been through the lifecycle, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedToolCall {
    /// The provider already ran it; the runtime has nothing to do.
    ProviderExecuted(ToolCall),
    /// It may be dispatched as it stands.
    Ready(ToolCall),
    /// It will not be dispatched, and this is what the model is told.
    Blocked {
        /// The call that was refused.
        call: ToolCall,
        /// Why.
        kind: PreparedToolBlockKind,
        /// The tool-result body standing in for the call's output.
        model_output: String,
    },
}

impl PreparedToolCall {
    /// A refusal decided outside this module, carrying its own body.
    #[must_use]
    pub fn blocked(mut call: ToolCall, kind: PreparedToolBlockKind, model_output: String) -> Self {
        make_blocked_replay_safe(&mut call);
        Self::Blocked {
            call,
            kind,
            model_output,
        }
    }

    /// The call, whatever happened to it.
    #[must_use]
    pub const fn call(&self) -> &ToolCall {
        match self {
            Self::ProviderExecuted(call) | Self::Ready(call) => call,
            Self::Blocked { call, .. } => call,
        }
    }

    /// Why it was refused, if it was.
    #[must_use]
    pub const fn blocked_kind(&self) -> Option<PreparedToolBlockKind> {
        match self {
            Self::ProviderExecuted(_) | Self::Ready(_) => None,
            Self::Blocked { kind, .. } => Some(*kind),
        }
    }

    /// Takes the body the model is shown in place of the call's output.
    #[must_use]
    pub fn into_blocked_output(self) -> Option<String> {
        match self {
            Self::ProviderExecuted(_) | Self::Ready(_) => None,
            Self::Blocked { model_output, .. } => Some(model_output),
        }
    }

    /// Takes the call back out.
    #[must_use]
    pub fn into_call(self) -> ToolCall {
        match self {
            Self::ProviderExecuted(call) | Self::Ready(call) => call,
            Self::Blocked { call, .. } => call,
        }
    }
}

/// Puts a call through the `PreToolUse` checkpoint.
///
/// A provider-executed call is passed straight through: it has already run, so
/// there is nothing left to permit. Arguments the model mangled are refused
/// before any handler sees them, because a handler shown unparseable arguments
/// can only guess at what the call meant.
///
/// # Errors
///
/// Returns [`TurnCancelledError`] when cancellation was asked for before the
/// handlers ran or while they were running. Every other way a handler can fail
/// to answer comes back as a blocked call.
pub async fn prepare_tool_call(
    lifecycle: &LifecycleContext<'_>,
    cancel: &CancelToken,
    checkpoint: PreToolUseCheckpoint,
) -> Result<PreparedToolCall, TurnCancelledError> {
    if matches!(checkpoint.call.provenance, Provenance::ProviderExecuted { .. }) {
        return Ok(PreparedToolCall::ProviderExecuted(checkpoint.call));
    }
    match argument_shape(&checkpoint.call) {
        ArgumentShape::Object => {}
        ArgumentShape::NonObject => {
            return Ok(refuse(checkpoint.call, Refusal::NonObjectArguments));
        }
        ArgumentShape::Malformed => {
            let diagnostic = ArgumentDiagnostic::of(&checkpoint.call.arguments_json);
            return Ok(refuse(checkpoint.call, Refusal::MalformedArguments(diagnostic)));
        }
    }

    let input = pre_tool_use_input(lifecycle, &checkpoint);
    let action = match dispatch_pre_tool_use(lifecycle, cancel, input).await {
        Ok(action) => action,
        Err(PreToolUseFailure::Cancelled) => return Err(TurnCancelledError),
        Err(PreToolUseFailure::FailedClosed) => {
            return Ok(refuse(checkpoint.call, Refusal::FailedClosed));
        }
    };
    if cancel.is_cancelled() {
        return Err(TurnCancelledError);
    }

    Ok(prepared_from_action(checkpoint.call, action))
}

/// Asks the `Stop` hook whether the turn may finish.
///
/// # Errors
///
/// Returns [`TurnCancelledError`] when cancellation was asked for before or during
/// the dispatch. A cancelled turn is over, so whether it may continue is no
/// longer a question worth an answer.
pub async fn dispatch_stop_checkpoint(
    lifecycle: &LifecycleContext<'_>,
    cancel: &CancelToken,
    checkpoint: StopCheckpoint,
) -> Result<StopAction, TurnCancelledError> {
    if cancel.is_cancelled() {
        return Err(TurnCancelledError);
    }
    let action = lifecycle
        .view
        .run_stop(StopInput {
            invocation: lifecycle.invocation(checkpoint.turn),
            step: checkpoint.step,
            assistant_text: checkpoint.assistant_text,
            provider_disposition: checkpoint.provider_disposition,
            can_continue: checkpoint.can_continue,
        })
        .await;
    if cancel.is_cancelled() {
        return Err(TurnCancelledError);
    }
    Ok(action)
}

/// Tells the `PostTurnEnd` hook how the turn ended.
pub async fn dispatch_post_turn_end_checkpoint(lifecycle: &LifecycleContext<'_>, checkpoint: PostTurnEndCheckpoint) {
    lifecycle
        .view
        .run_post_turn_end(PostTurnEndInput {
            invocation: lifecycle.invocation(checkpoint.turn),
            outcome: checkpoint.outcome,
            provider_disposition: checkpoint.provider_disposition,
        })
        .await;
}

/// Tells the `AttentionRequired` hook what the turn is waiting for.
pub async fn dispatch_attention_required_checkpoint(
    lifecycle: &LifecycleContext<'_>,
    checkpoint: AttentionRequiredCheckpoint,
) {
    lifecycle
        .view
        .run_attention_required(AttentionRequiredInput {
            invocation: lifecycle.invocation(checkpoint.turn),
            kind: checkpoint.kind,
        })
        .await;
}

/// Tells the `TurnStart` hook that `turn` has begun.
///
/// Fired before the turn opens, so a turn that is closed again while opening
/// still had a start to match the `PostTurnEnd` that closes it.
pub async fn dispatch_turn_start_checkpoint(lifecycle: &LifecycleContext<'_>, turn: TurnId) {
    lifecycle
        .view
        .run_turn_start(TurnStartInput {
            invocation: lifecycle.invocation(turn),
        })
        .await;
}

/// Lets the `PrepareRequest` hook replace what `turn` is told before it asks `model`.
///
/// Returns the configuration to run the turn under instead, or `None` when no handler replaced
/// anything, so a turn with no such handler neither copies its configuration nor changes what a
/// provider has cached.
pub async fn dispatch_prepare_request_checkpoint(
    lifecycle: &LifecycleContext<'_>,
    turn: TurnId,
    model: &str,
    config: &RuntimeConfig,
) -> Option<RuntimeConfig> {
    if !lifecycle.view.has_prepare_request() {
        return None;
    }
    let action = lifecycle
        .view
        .run_prepare_request(PrepareRequestInput {
            invocation: lifecycle.invocation(turn),
            model: model.to_owned(),
            system_prompt: config.preamble.system_prompt.clone(),
            turn_guidance: config.preamble.turn_guidance.clone(),
        })
        .await;
    let PrepareRequestAction::Replace {
        system_prompt,
        turn_guidance,
    } = action
    else {
        return None;
    };
    let mut prepared = config.clone();
    // The digest names the shipped prompt and guidance together; a turn sent anything else runs
    // under no definition the host served.
    prepared.preamble.definition = None;
    if let Some(system_prompt) = system_prompt {
        prepared.preamble.system_prompt = system_prompt;
    }
    if let Some(turn_guidance) = turn_guidance {
        prepared.preamble.turn_guidance = turn_guidance;
    }
    Some(prepared)
}

/// Tells the `SessionStart` hook which session is live.
///
/// The context's scope names the session; `resumable` says whether it is on
/// disk yet.
pub async fn dispatch_session_start(lifecycle: &LifecycleContext<'_>, resumable: bool) {
    lifecycle
        .view
        .run_session_start(SessionStartInput {
            invocation: lifecycle.invocation_outside_turn(),
            resumable,
        })
        .await;
}

/// Tells the `SessionEnd` hook the session in the context's scope is ending.
pub async fn dispatch_session_end(lifecycle: &LifecycleContext<'_>) {
    lifecycle
        .view
        .run_session_end(SessionEndInput {
            invocation: lifecycle.invocation_outside_turn(),
        })
        .await;
}

enum PreToolUseFailure {
    Cancelled,
    FailedClosed,
}

async fn dispatch_pre_tool_use(
    lifecycle: &LifecycleContext<'_>,
    cancel: &CancelToken,
    input: PreToolUseInput,
) -> Result<PreToolUseAction, PreToolUseFailure> {
    if cancel.is_cancelled() {
        return Err(PreToolUseFailure::Cancelled);
    }
    lifecycle.view.run_pre_tool_use(input).await.map_err(|_| {
        if cancel.is_cancelled() {
            PreToolUseFailure::Cancelled
        } else {
            PreToolUseFailure::FailedClosed
        }
    })
}

fn pre_tool_use_input(lifecycle: &LifecycleContext<'_>, checkpoint: &PreToolUseCheckpoint) -> PreToolUseInput {
    PreToolUseInput {
        invocation: lifecycle.invocation(checkpoint.turn),
        step: checkpoint.step,
        call_id: checkpoint.call.id.clone(),
        tool: checkpoint.call.name.clone(),
        arguments_json: checkpoint.call.arguments_json.clone(),
    }
}

fn prepared_from_action(mut call: ToolCall, action: PreToolUseAction) -> PreparedToolCall {
    match action {
        PreToolUseAction::Unchanged => PreparedToolCall::Ready(call),
        PreToolUseAction::Rewrite { arguments_json } => {
            call.arguments_json = arguments_json;
            PreparedToolCall::Ready(call)
        }
        PreToolUseAction::Block { reason } => refuse(call, Refusal::Blocked { reason }),
    }
}

enum Refusal {
    MalformedArguments(Option<ArgumentDiagnostic>),
    NonObjectArguments,
    Blocked { reason: String },
    FailedClosed,
}

impl Refusal {
    const fn kind(&self) -> PreparedToolBlockKind {
        match self {
            Self::MalformedArguments(_) | Self::NonObjectArguments => PreparedToolBlockKind::MalformedArguments,
            Self::Blocked { .. } => PreparedToolBlockKind::LifecycleBlock,
            Self::FailedClosed => PreparedToolBlockKind::LifecycleFailedClosed,
        }
    }

    fn body(self, tool: ToolName) -> String {
        match self {
            Self::MalformedArguments(Some(diagnostic)) => {
                ExecutionFailure::diagnosed_malformed_arguments(tool, diagnostic).to_json()
            }
            Self::MalformedArguments(None) => ExecutionFailure::malformed_arguments(tool).to_json(),
            Self::NonObjectArguments => {
                ExecutionFailure::new(tool, "Tool arguments must be a JSON object. The call was not executed.")
                    .suggesting("Reissue the tool call with a JSON object matching the tool schema.")
                    .to_json()
            }
            Self::Blocked { reason } => ExecutionFailure::blocked_before_use(tool, reason).to_json(),
            Self::FailedClosed => ExecutionFailure::failed_closed(tool).to_json(),
        }
    }
}

fn refuse(call: ToolCall, refusal: Refusal) -> PreparedToolCall {
    let kind = refusal.kind();
    let model_output = refusal.body(call.name.clone());
    PreparedToolCall::blocked(call, kind, model_output)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArgumentShape {
    Object,
    NonObject,
    Malformed,
}

fn argument_shape(call: &ToolCall) -> ArgumentShape {
    if call.argument_integrity() == ArgumentIntegrity::MalformedJson {
        return ArgumentShape::Malformed;
    }
    match serde_json::from_str::<serde_json::Value>(&call.arguments_json) {
        Ok(serde_json::Value::Object(_)) => ArgumentShape::Object,
        Ok(
            serde_json::Value::Null
            | serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::String(_)
            | serde_json::Value::Array(_),
        ) => ArgumentShape::NonObject,
        Err(_) => ArgumentShape::Malformed,
    }
}

/// The call as the conversation replays it to the provider.
///
/// Arguments the runtime will refuse are replaced with `{}`, the same as the refusal
/// itself, so a continuation never re-sends bytes no wire can encode and the
/// model's refusal body ("shows its arguments as {}") describes what it sees.
#[must_use]
pub fn replay_safe_call(mut call: ToolCall) -> ToolCall {
    make_blocked_replay_safe(&mut call);
    call
}

fn make_blocked_replay_safe(call: &mut ToolCall) {
    if matches!(call.provenance, Provenance::Local) && argument_shape(call) != ArgumentShape::Object {
        call.arguments_json = "{}".to_owned();
    }
}

#[cfg(test)]
mod tests;
