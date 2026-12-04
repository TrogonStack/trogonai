//! What a prompt is while it waits its turn.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_images::ImageCatalog;
use trogonai_harness_input::PastedBlock;
use trogonai_harness_output::compaction_activity::OperationId;
use trogonai_harness_permissions::RootUserContext;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_skills::{SkillName, SkillSource};
use trogonai_harness_subagent::managed_owner::SteeringReceipt;
use trogonai_harness_tooling::subagent_label::SteeringDelivery;
use trogonai_harness_tooling::{OutputLimit, Stream};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::config::{CredentialSource, ReasoningEffort};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{HistoryTurn, SnapshotFileHold};
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::span::ImageToken;
use trogonai_harness_types::{ModelId, ProviderAuthorization, ProviderRouting, Span, ToolLifecycleId, TurnId};

use crate::context_contract::GatheredContextSnapshot;

/// What the person asked of the model, for a turn that has not started yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTurnSettings {
    /// How much of a tool's output the model may be shown.
    pub result_limit: OutputLimit,
    /// Whether the first call of the turn is forced, offered, or forbidden.
    pub first_call_tool_choice: ToolChoice,
    /// Whether the turn asks for the quicker of the model's two speeds.
    pub fast_mode: bool,
    /// Explicit premium latency preference.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierPreference,
    /// How hard the model should think, when it offers the choice.
    pub effort: ReasoningEffort,
    /// Which gateway providers may serve the turn.
    pub routing: ProviderRouting,
}

impl Default for AgentTurnSettings {
    fn default() -> Self {
        Self {
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            result_limit: OutputLimit::DEFAULT,
            first_call_tool_choice: ToolChoice::default(),
            fast_mode: false,
            effort: ReasoningEffort::default(),
            routing: ProviderRouting::gateway_default(),
        }
    }
}

/// A skill the turn brings with it, and the directory it was found in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillBinding {
    /// What the skill is called.
    pub name: SkillName,
    /// Where the skill lives.
    pub path: PathBuf,
}

impl SkillBinding {
    /// Binds `name` to the directory it was found in.
    #[must_use]
    pub fn new(name: SkillName, path: impl Into<PathBuf>) -> Self {
        Self {
            name,
            path: path.into(),
        }
    }

    /// The skill's registered name.
    #[must_use]
    pub const fn name(&self) -> &SkillName {
        &self.name
    }

    /// Where the skill lives.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// A skill mention in what the person typed, and where it sits.
///
/// They are a [`Span`] and a [`SkillBinding`]: the mention is one range, and it names one
/// skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDisplaySpan {
    /// The bytes the mention occupies in the raw text.
    pub span: Span,
    /// The skill the mention names.
    pub binding: SkillBinding,
    /// Which convention's directory the skill came from, when it is worth
    /// showing.
    pub display_source: Option<SkillSource>,
    /// Whether the separator after the mention belongs to the mention, and so
    /// goes when the mention goes.
    pub owns_trailing_separator: bool,
}

impl SkillDisplaySpan {
    /// A mention of `binding` occupying `span`, from no named convention.
    #[must_use]
    pub fn new(span: Span, binding: SkillBinding) -> Self {
        Self {
            span,
            binding,
            display_source: None,
            owns_trailing_separator: false,
        }
    }

    /// The same mention, shown as coming from `source`.
    #[must_use]
    pub fn from_source(mut self, source: SkillSource) -> Self {
        self.display_source = Some(source);
        self
    }

    /// The same mention, owning the separator that follows it.
    #[must_use]
    pub fn owning_trailing_separator(mut self) -> Self {
        self.owns_trailing_separator = true;
        self
    }
}

/// A prompt to begin, along with the skills it mentions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeginPromptWithSkillBindings {
    /// What the person submitted.
    pub prompt: UserTurn,
    /// The skills the turn brings with it.
    pub skill_bindings: Vec<SkillBinding>,
    /// Where each skill was mentioned in the raw text.
    pub skill_display_spans: Vec<SkillDisplaySpan>,
}

/// What is put back in the composer when a queued prompt is reviewed.
///
/// A queued prompt is stored as the text the model would be sent, which is not
/// the text the person typed: pastes and images were folded in. Editing has to
/// give back what was typed, so the placeholders and what stands behind them are
/// kept alongside.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueReviewDraft {
    /// The raw text, with its placeholders still in it.
    pub input: String,
    /// The pastes the placeholders stand for.
    pub pasted_blocks: Vec<PastedBlock>,
    /// The images the placeholders stand for.
    pub image_tokens: Vec<ImageToken>,
    /// The skill mentions in the raw text.
    pub skill_display_spans: Vec<SkillDisplaySpan>,
}

/// A prompt waiting for the model to be free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPromptDraft {
    /// The turn this prompt will become.
    pub turn_id: TurnId,
    /// The text the model would be sent.
    pub prompt: String,
    /// What the person attached.
    pub images: Vec<ImageAttachment>,
    /// The skill mentions in the text the model would be sent.
    pub skill_display_spans: Vec<SkillDisplaySpan>,
    /// What to put back in the composer, when the two texts differ.
    pub review_draft: Option<QueueReviewDraft>,
}

impl QueuedPromptDraft {
    /// The text to put back in the composer.
    #[must_use]
    pub fn review_input(&self) -> &str {
        self.review_draft
            .as_ref()
            .map_or(self.prompt.as_str(), |review| review.input.as_str())
    }

    /// The skill mentions that sit in [`Self::review_input`].
    #[must_use]
    pub fn review_skill_display_spans(&self) -> &[SkillDisplaySpan] {
        self.review_draft
            .as_ref()
            .map_or(self.skill_display_spans.as_slice(), |review| {
                review.skill_display_spans.as_slice()
            })
    }
}

/// What the queue looks like from outside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueuePreview {
    /// How many prompts are waiting.
    pub count: usize,
    /// Whether the queue is holding rather than feeding the model.
    pub paused: bool,
}

/// Why a queued prompt was put back in the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueueReviewReason {
    /// A person explicitly opened the queue for review.
    Manual,
    /// Cancellation returned queued prompts for review.
    PostCancel,
}

impl QueueReviewReason {
    /// The name a trace records this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::PostCancel => "post_cancel",
        }
    }
}

/// How much a turn is allowed to do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionSnapshot {
    /// How much the turn asks before acting.
    pub mode: PermissionMode,
}

/// Output a running command produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutputChunk {
    /// The tool call the output belongs to, when it belongs to one.
    pub lifecycle_id: Option<ToolLifecycleId>,
    /// Which of the command's two streams it came from.
    pub stream: Stream,
    /// The output itself.
    pub text: String,
}

/// The distinct skills the mentions name, in the order first mentioned.
///
/// Two mentions of the same skill bind it once: the binding is what the turn is
/// given, and giving it twice would put the skill's instructions in front of the
/// model twice.
#[must_use]
pub fn skill_bindings_from_display_spans(spans: &[SkillDisplaySpan]) -> Vec<SkillBinding> {
    let mut bindings: Vec<SkillBinding> = Vec::new();
    for span in spans {
        if bindings.iter().any(|binding| binding.path == span.binding.path) {
            continue;
        }
        bindings.push(span.binding.clone());
    }
    bindings
}

/// Where a turn is routed and what pays for it.
///
/// Four reference fields nothing ever chooses separately: a queued prompt is answered by one
/// model, on one credential, billed to one team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRoute {
    /// Which model answers.
    pub model: ModelId,
    /// What authorizes the call.
    pub authorization: ProviderAuthorization,
    /// Where the credential came from, when that is known.
    pub credential_source: Option<CredentialSource>,
}

/// How a queued prompt relates to the turn already in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptDelivery {
    /// A new turn with no relation to the active one.
    #[default]
    Ordinary,
    /// Steering for the turn already running.
    ActiveTurn(TurnId),
    /// A continuation of the active turn after an interruption.
    Continuation,
}

impl PromptDelivery {
    /// The turn steering is bound to, when it is bound to one.
    #[must_use]
    pub fn active_turn_id(self) -> Option<TurnId> {
        match self {
            Self::ActiveTurn(turn_id) => Some(turn_id),
            Self::Ordinary | Self::Continuation => None,
        }
    }

    /// Whether this prompt steers work already underway.
    #[must_use]
    pub const fn is_steering(self) -> bool {
        !matches!(self, Self::Ordinary)
    }

    /// Whether this prompt continues an interrupted turn.
    #[must_use]
    pub const fn is_continuation(self) -> bool {
        matches!(self, Self::Continuation)
    }
}

/// What ended a steering boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteeringBoundaryKind {
    /// The model finished the turn on its own.
    Model,
    /// Somebody cancelled the turn.
    Cancelled,
    /// The turn is finishing and may absorb direct steering once more.
    Finalizing,
}

/// What the worker does with steering that arrived during a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteeringBoundaryResult {
    /// Nothing was waiting.
    None,
    /// The same turn should continue with these messages.
    ContinueTurn(Vec<String>),
    /// The steering should start a fresh turn.
    Handoff,
    /// The active turn should stop.
    Interrupt,
}

/// Context compaction waiting behind ordinary prompts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCompactionTask {
    /// The turn the compaction becomes.
    pub turn_id: TurnId,
    /// Which compaction operation this is, when the activity layer named one.
    pub operation_id: Option<OperationId>,
    /// Which model runs the compaction.
    pub model: ModelId,
    /// Which provider route answers.
    pub provider: ProviderId,
    /// What authorizes the call.
    pub authorization: ProviderAuthorization,
    /// Where the credential came from, when that is known.
    pub credential_source: Option<CredentialSource>,
    /// The conversation being summarized.
    pub history: Vec<HistoryTurn>,
    /// How much leading history lacks corrected result provenance.
    pub unversioned_history_count: usize,
}

/// What the worker takes next from its queue.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum WorkItem {
    /// A prompt waiting for the model.
    Prompt(QueuedPrompt),
    /// Context compaction waiting its turn.
    CompactContext(ContextCompactionTask),
}

/// A durable turn being picked up where it stopped.
///
/// Here the flag lives inside the checkpoint it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRecovery {
    /// The turn to resume.
    pub checkpoint: RecoveryCheckpoint,
    /// Whether this surface already shows the checkpoint's assistant source.
    ///
    /// Recovery still restores the source, for overlap and for persistence, but
    /// publishes only what is new.
    pub source_already_presented: bool,
}

/// Why an acknowledged checkpoint is being continued.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecoveryContinuation {
    /// Existing crash, interruption and indeterminate-effect recovery semantics.
    #[default]
    Faulted,
    /// A current host owner resumes an explicitly yielded, confirmed-result turn.
    Yielded,
}

/// A prompt that has been accepted and is waiting for the model.
///
/// Everything the turn will need is settled at the moment it is queued, not at
/// the moment it starts: a person may change the model or the permission mode
/// while three prompts are waiting, and what that does to the queue is the
/// runtime's decision to make explicitly, not a lookup at start time.
#[derive(Debug, Clone)]
pub struct QueuedPrompt {
    /// The turn this becomes, assigned when it is queued.
    pub turn_id: TurnId,
    /// Delivery state shared with the owner of managed-child feedback.
    pub steering_receipt: Option<SteeringReceipt>,
    /// What the model is asked.
    pub prompt: String,
    /// What this prompt attaches.
    pub images: Vec<ImageAttachment>,
    /// Everything an id in this turn is allowed to name.
    pub authorized_image_catalog: ImageCatalog,
    /// Which provider answers.
    pub provider: trogonai_harness_types::ProviderId,
    /// Where the turn is routed.
    pub route: PromptRoute,
    /// What the turn may do without asking.
    pub permission: PermissionSnapshot,
    /// The conversation the model is answering.
    pub history: Vec<HistoryTurn>,
    /// What the person actually asked for, as a classifier is allowed to read it.
    pub root_user_intent_context: Option<RootUserContext>,
    /// What has already been granted.
    pub grants: SessionGrants,
    /// The skills this prompt mentions.
    pub skill_bindings: Vec<SkillBinding>,
    /// Where those mentions are in the text.
    pub skill_display_spans: Vec<SkillDisplaySpan>,
    /// What to put back in the composer if this prompt is pulled out for review.
    pub review_draft: Option<QueueReviewDraft>,
    /// What was gathered for this turn before it started.
    pub context_snapshot: GatheredContextSnapshot,
    /// How the turn is run.
    pub agent_settings: AgentTurnSettings,
    /// What keeps this prompt's snapshot files alive.
    pub snapshot_file_holds: Vec<Arc<dyn SnapshotFileHold>>,
    /// The durable turn being resumed, when this prompt resumes one.
    pub recovery: Option<QueuedRecovery>,
    /// Trusted runtime continuation classification, never caller-supplied permission.
    pub recovery_continuation: RecoveryContinuation,
    /// How this prompt relates to the turn already in flight.
    pub delivery: PromptDelivery,
}

impl QueuedPrompt {
    /// A prompt of plain text, attaching nothing and resuming nothing.
    #[must_use]
    pub fn new(prompt: impl Into<String>, route: PromptRoute, permission: PermissionSnapshot) -> Self {
        Self {
            turn_id: TurnId::new(0),
            steering_receipt: None,
            prompt: prompt.into(),
            images: Vec::new(),
            authorized_image_catalog: ImageCatalog::default(),
            provider: trogonai_harness_types::ProviderId::Gateway,
            route,
            permission,
            history: Vec::new(),
            root_user_intent_context: None,
            grants: SessionGrants::new(),
            skill_bindings: Vec::new(),
            skill_display_spans: Vec::new(),
            review_draft: None,
            context_snapshot: GatheredContextSnapshot::default(),
            agent_settings: AgentTurnSettings::default(),
            snapshot_file_holds: Vec::new(),
            recovery: None,
            recovery_continuation: RecoveryContinuation::Faulted,
            delivery: PromptDelivery::default(),
        }
    }

    /// What a surface is shown while this prompt waits.
    #[must_use]
    pub fn draft(&self) -> QueuedPromptDraft {
        QueuedPromptDraft {
            turn_id: self.turn_id,
            prompt: self.prompt.clone(),
            images: self.images.clone(),
            skill_display_spans: self.skill_display_spans.clone(),
            review_draft: self.review_draft.clone(),
        }
    }

    /// What the model is handed when this prompt becomes a turn.
    ///
    /// A prompt that continues a saved turn is that turn, so it keeps what
    /// clients were told the turn goes by.
    #[must_use]
    pub fn user_turn(&self) -> UserTurn {
        let saved = self.recovery.as_ref().map(|recovery| &recovery.checkpoint.user);
        UserTurn {
            text: self.prompt.clone(),
            images: self.images.clone(),
            work_id: None,
            message_id: saved.and_then(|saved| saved.message_id.clone()),
            operations: saved.map(|saved| saved.operations.clone()).unwrap_or_default(),
        }
    }

    pub(crate) fn mark_steering_applied(&self) {
        if let Some(receipt) = &self.steering_receipt {
            receipt.store(SteeringDelivery::Applied);
        }
    }

    pub(crate) fn mark_steering_not_applied(&self) {
        if let Some(receipt) = &self.steering_receipt
            && receipt.load() == SteeringDelivery::Queued
        {
            receipt.store(SteeringDelivery::NotApplied);
        }
    }
}

#[cfg(test)]
mod tests;
