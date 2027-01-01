//! What one agent runtime was set up to do, for every turn it runs.

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_config::context_limits::Limits as ContextLimits;
use trogonai_harness_contracts::provider::{ResponsesCacheKey, ResponsesPresentation};
use trogonai_harness_gateway::ChatUrl;
use trogonai_harness_host::CancelToken;
use trogonai_harness_permissions::RootUserContext;
use trogonai_harness_permissions::classification::{ReviewOrigin, RootRequestSource};
use trogonai_harness_types::ContentHash;
use trogonai_harness_types::chat::Message;
use trogonai_harness_workspace::{AccessScope, WorkspaceRoot};

use crate::prompt_queue::AgentTurnSettings;
use crate::recovery::MAX_PROVIDER_ATTEMPTS;

pub use crate::tool_progress::{ProgressEvidenceCapacity, StalledRoundLimit, ToolProgressPolicy};

pub use crate::constants::{
    DEFAULT_STEP_LIMIT_NOTICE, REPORT_DUE_WRAP_UP_GUIDANCE, REPORT_DUE_WRAP_UP_MARK, STEP_LIMIT_WRAP_UP_GUIDANCE,
    STEP_LIMIT_WRAP_UP_MARK,
};

/// Presentation choices that cannot authorize new tools or enable unsupported cache features.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestPolicy {
    /// Fold identical completed reads according to the host policy.
    pub duplicate_reads: crate::repeated_reads::DuplicateReadPolicy,
    /// Put the skill catalog before tool guidance, keeping system instructions first.
    pub skills_before_guidance: bool,
    /// Omit explicit prompt caching and the session cache key.
    pub disable_prompt_caching: bool,
    /// Retain only the latest complete runtime snapshot in the current turn.
    pub omit_superseded_context: bool,
    /// Order and limit the already admitted schemas.
    pub tools: crate::tool_schema_advertisement::ToolAdvertisementPolicy,
}

/// Everything the runtime says to the model before the conversation starts.
///
/// The four stable pieces are what a provider may cache: they are the same on
/// every step of every turn, so they are sent in a fixed order and left alone.
/// The explicit skills section is the one piece that is not, because a person
/// naming a skill mid-conversation changes it, so it rides the per-step overlay
/// instead and a provider is told not to cache it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemPreamble {
    /// The instructions the agent runs under.
    pub system_prompt: String,
    /// What the person's own configuration says about the tools.
    pub custom_tool_guidance: String,
    /// The skills the agent may reach for, described once.
    pub skills_section: String,
    /// Whether `skills_section` left skills out for size, so the model can only find them by
    /// searching.
    pub skills_omitted: bool,
    /// Full named-skill instructions bound to the originating user turn.
    pub explicit_skills_section: String,
    /// Guidance attached once to each user turn as a context note, which a
    /// provider receives beside the request instead of in the system prompt.
    pub turn_guidance: String,
    /// The [`trogonai_harness_config::PromptPolicy::digest`] of the definition
    /// the system prompt and turn guidance came from, which telemetry reports
    /// as the agent's version. Absent when the system prompt was replaced
    /// outright, since the turn then runs under no definition the host served.
    pub definition: Option<ContentHash>,
}

impl SystemPreamble {
    /// The system messages every request of the turn opens with.
    ///
    /// Blank pieces are left out rather than sent empty: a system message with
    /// nothing in it still costs a turn boundary the provider has to read.
    #[must_use]
    pub fn stable_prefix(&self) -> Vec<Message> {
        self.ordered_prefix(false)
    }

    pub(crate) fn ordered_prefix(&self, skills_before_guidance: bool) -> Vec<Message> {
        let mut messages = Vec::new();
        if !self.system_prompt.is_empty() {
            messages.push(Message::system(self.system_prompt.clone()));
        }
        let mut sections = [&self.custom_tool_guidance, &self.skills_section];
        if skills_before_guidance {
            sections.reverse();
        }
        for section in sections {
            if !section.is_empty() {
                messages.push(Message::system(section.clone()));
            }
        }
        messages
    }

    /// Named skills remain with their user turn instead of changing instructions.
    #[must_use]
    pub fn ephemeral_overlay(&self) -> Vec<Message> {
        Vec::new()
    }
}

/// Where a turn's requests go and how many times they may be asked.
///
/// The two counts answer different questions. `retry_count` is what one request
/// may spend on a transport that dropped it, and `max_provider_attempts` is what
/// the whole turn may spend on a provider that answered but answered badly. A
/// turn that conflated them would retry a refusal as though it were a timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayTarget {
    /// Where a completion request is sent.
    pub chat_url: ChatUrl,
    /// How many times the transport may re-send one request.
    pub retry_count: usize,
    /// How many times the turn may ask a provider that keeps answering badly.
    pub max_provider_attempts: u32,
}

impl GatewayTarget {
    /// A target asking `chat_url`, retrying one request `retry_count` times.
    #[must_use]
    pub fn new(chat_url: ChatUrl, retry_count: usize) -> Self {
        Self {
            chat_url,
            retry_count,
            max_provider_attempts: MAX_PROVIDER_ATTEMPTS,
        }
    }
}

/// What a turn does with the last step its budget allows.
///
/// A root turn has a person watching who can say "continue", so failing with a
/// notice hands control back to them. A child has only the model that
/// delegated to it, and a failure tells that model nothing about what the
/// child got done, so a child spends its last step summarizing instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StepLimitPolicy {
    /// The last step is like any other, and a turn that has not finished by
    /// the end of it fails with the budget's notice.
    #[default]
    Fail,
    /// The last step lets the model call no tool and asks it for a summary, and the
    /// turn completes on that summary, marked as cut short. The step is one of
    /// the budget's, not one beyond it.
    WrapUp,
    /// End normally with a named limit notice. Token and permission stops still fail.
    ReturnNotice(&'static str),
}

/// Actions allowed when a provider ends a step without a usable final answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplyPolicy {
    /// Maximum consecutive completed empty responses to retry.
    pub empty_retries: u8,
    /// Cancellable delay between empty attempts.
    pub retry_delay: std::time::Duration,
    /// Continue a text cutoff within a finite step budget.
    pub continue_cutoff: bool,
}

/// How to separate quoted history from a summarizer's task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryFraming {
    /// Enclose the conversation in tags before the task.
    Conversation,
    /// Introduce the conversation and instructions with separate headings.
    Headings,
}

/// How calls and results appear in an active turn's summarization request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryTranscript {
    /// A separate line per tool call with its original JSON object.
    JsonArguments,
    /// One line per assistant batch, with named arguments.
    NamedArguments,
}

/// Presentation of a summary that replaces the opening task and older steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitSummary {
    /// How the summarizer sees tool exchanges.
    pub transcript: SummaryTranscript,
    /// Text before the validated summary in the continuation.
    pub prefix: &'static str,
    /// Text after the validated summary in the continuation.
    pub suffix: &'static str,
}

/// Instructions around the runtime's quoted transcript for standalone summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryPrompt {
    /// Optional split-turn layout. Other summaries use the standard quoted handoff.
    pub split: Option<SplitSummary>,
    /// Delimiters for the quoted conversation.
    pub framing: SummaryFraming,
    /// System instructions for a summarizer with no tools.
    pub system: &'static str,
    /// Summary format requested after the quoted conversation.
    pub task: &'static str,
}

/// How a tool-free summary uses the configured Responses endpoint.
/// The model's ceiling and the accepted handoff size remain independent bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResponsesSummary {
    /// Optional style wording for a standalone summary.
    pub prompt: Option<&'static SummaryPrompt>,
    /// Wording for the beginning of a turn whose later steps remain visible.
    pub active_prompt: Option<&'static SummaryPrompt>,
    /// Optional upper bound within the model's output budget.
    pub ceiling: Option<std::num::NonZeroU32>,
    /// Whether a summary shares the session's prompt cache.
    pub share_cache: bool,
}

/// Independent choices for a turn, resolved against its effective limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnPolicy {
    /// Wire choices on a configured Responses route.
    pub responses: ResponsesPresentation,
    /// Opt into the model's effort and budget on summary calls.
    pub responses_summary: Option<ResponsesSummary>,
    /// How the provider sees errors from executed tools.
    pub tool_errors: trogonai_harness_contracts::provider::ToolErrorPresentation,
    /// What to do with an empty or truncated reply.
    pub replies: ReplyPolicy,
    /// Whether a finite step bound also sets the allowance for repeated tool evidence.
    pub stall_until_limit: bool,
    /// What to do once all steps are spent.
    pub on_limit: StepLimitPolicy,
}

impl TurnPolicy {
    /// Apply the resolved budget. An unlimited turn keeps the ordinary stall guard.
    pub fn apply(self, config: &mut RuntimeConfig) {
        config.tool_errors = self.tool_errors;
        config.responses = self.responses;
        config.prompt_cache_key = None;
        config.replies = self.replies;
        if let MaxAgentSteps::UpTo(limit) = config.steps.limit {
            if self.stall_until_limit {
                config.tool_progress = config.tool_progress.with_stall_limit(StalledRoundLimit::new(limit));
                if config.steps.pacing == StepPacing::Silent {
                    config.tool_progress = config.tool_progress.without_stall_reminder();
                }
            }
            config.steps.on_limit = self.on_limit;
            if let StepLimitPolicy::ReturnNotice(label) = self.on_limit {
                config.steps.notice = format!("{label}={limit} reached");
            }
        } else {
            config.replies.continue_cutoff = false;
        }
    }
}

/// Whether the model is told how many of its steps are left.
///
/// A bounded turn is paced by default: it hears its limit at the start, again
/// halfway, and on every step of the last quarter. An agent that is meant to
/// see only its own conversation stops at the limit all the same, but is never
/// told about it beforehand.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StepPacing {
    /// The model is told its remaining steps as the turn goes.
    #[default]
    Announced,
    /// The model is told nothing about its remaining steps.
    Silent,
}

/// How far a turn may go on its own, and what to say when it stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepBudget {
    /// How many steps the turn may take before it has to hand back.
    pub limit: MaxAgentSteps,
    /// What the person is told when it does.
    pub notice: String,
    /// What the turn does with its last step.
    pub on_limit: StepLimitPolicy,
    /// Whether the model hears how many steps are left before it gets there.
    pub pacing: StepPacing,
}

impl Default for StepBudget {
    fn default() -> Self {
        Self {
            limit: MaxAgentSteps::default(),
            notice: DEFAULT_STEP_LIMIT_NOTICE.to_owned(),
            on_limit: StepLimitPolicy::default(),
            pacing: StepPacing::default(),
        }
    }
}

impl StepBudget {
    /// A budget of `limit` steps, ending with the notice everything else uses.
    #[must_use]
    pub fn of(limit: MaxAgentSteps) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// The same budget, spending its last step on a summary instead of failing.
    #[must_use]
    pub fn wrapping_up(self) -> Self {
        Self {
            on_limit: StepLimitPolicy::WrapUp,
            ..self
        }
    }

    /// The same budget, paced as `pacing` says.
    #[must_use]
    pub fn paced(self, pacing: StepPacing) -> Self {
        Self { pacing, ..self }
    }

    /// Whether step `step`, counting from zero, is the one spent wrapping up.
    ///
    /// Only the last step the limit allows is, and never the first: a turn
    /// with a single step has done nothing yet to summarize, so it keeps its
    /// tools and ends however an ordinary last step would.
    #[must_use]
    pub const fn wraps_up_at(&self, step: usize) -> bool {
        matches!(self.on_limit, StepLimitPolicy::WrapUp)
            && step > 0
            && self.limit.allows_step(step)
            && !self.limit.allows_step(step + 1)
    }
}

/// Whose words a turn's permission reviews are weighed against.
///
/// The owned counterpart of [`RootRequestSource`], which borrows all of this for
/// the length of one review. A root turn speaks for the person because the
/// person typed its prompt; a child turn does not, so it is told separately what
/// the person asked and is judged against that instead of against a prompt some
/// model wrote for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootAuthority {
    /// Whose turn this is.
    pub origin: ReviewOrigin,
    /// What the person asked for, as a child was told it.
    pub context: Option<RootUserContext>,
    /// What the person said, in the order they said it.
    pub messages: Vec<String>,
    /// Whether the person's side of the conversation was handed down whole.
    pub evidence_complete: bool,
    /// Whether this turn's own prompt was handed down as the person's words.
    pub current_prompt_is_root_authority: bool,
}

impl RootAuthority {
    /// The person's own turn, speaking for themselves.
    #[must_use]
    pub fn root() -> Self {
        Self::default()
    }

    /// What a review borrows for the length of one decision.
    #[must_use]
    pub fn source(&self) -> RootRequestSource<'_> {
        RootRequestSource {
            origin: self.origin,
            current_prompt_is_root_authority: self.current_prompt_is_root_authority,
            root_context: self.context.as_ref(),
            root_user_messages: &self.messages,
        }
    }

    /// What the person asked for, for a child acting on their behalf.
    ///
    /// A root turn has nothing to carry here: its own prompt is the request, and
    /// repeating it as context would let the turn cite itself.
    #[must_use]
    pub fn intent_context(&self) -> &str {
        match self.origin {
            ReviewOrigin::Root => "",
            ReviewOrigin::Subagent => self.context.as_ref().map_or("", RootUserContext::as_str),
        }
    }
}

/// How a turn keeps its conversation inside the model's context window.
///
/// Every strategy still refuses a request that cannot fit at all: the turn
/// fails before it is sent and the person gets their prompt back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HistoryStrategy {
    /// The turn opens with as much of the conversation as a quarter of the
    /// model's usable input holds, and drops older turns once when a request
    /// reaches four fifths of it or the provider refuses one as too long.
    #[default]
    Shed,
    /// The turn sends the whole conversation and never drops any of it.
    Whole,
    /// The turn sends the conversation while the request leaves this many
    /// tokens of the window free, and drops older turns once when it does not.
    ReserveTokens(u32),
    /// The turn sends the whole conversation and never drops any of it. Once
    /// a request takes more input than the window less `reserve` tokens, the
    /// session summarizes older turns the way a requested compaction does.
    Summarize {
        /// The tokens of the window the conversation leaves free before it
        /// is summarized.
        reserve: u32,
        /// Recent tokens kept unsummarized when older history is compacted.
        keep_recent: u32,
    },
    /// The turn sends the whole conversation. When a known window is past
    /// the reserve mark, older turns are compacted as a fallback even if
    /// ordinary compaction is off. An eligible overflow compact-and-retries
    /// once.
    Fallback {
        /// The tokens of the window the conversation leaves free before
        /// fallback compaction runs.
        reserve: u32,
        /// Recent tokens kept unsummarized when fallback compaction runs.
        keep_recent: u32,
    },
}

/// Everything one agent runtime was configured with.
///
/// Here that convention is the type: a caller cannot reach a chat URL without the retry budget
/// that governs it, or a step limit without the notice that explains it.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// What the model is told before the conversation.
    pub preamble: SystemPreamble,
    /// Request presentation for this run.
    pub request_policy: RequestPolicy,
    /// Where its requests go and what they may spend.
    pub gateway: GatewayTarget,
    /// How far the turn may go on its own.
    pub steps: StepBudget,
    /// How many tokens the turn's accepted replies may use before it stops.
    pub turn_tokens: trogonai_harness_config::MaxTurnTokens,
    /// How many tokens the whole session may spend, counted in the tally
    /// [`crate::turn_execution::TurnRunSeams::session_spent`] holds.
    pub session_tokens: trogonai_harness_config::MaxSessionTokens,
    /// How the turn keeps its conversation inside the model's context window.
    pub history: HistoryStrategy,
    /// Bounded observation of tool work, independent of the total step budget.
    pub tool_progress: ToolProgressPolicy,
    /// Recovery for completed empty and truncated answers.
    pub replies: ReplyPolicy,
    /// Presentation of requests to a configured Responses provider.
    pub responses: ResponsesPresentation,
    /// A pseudonymous partition for this session on the configured route.
    pub prompt_cache_key: Option<ResponsesCacheKey>,
    /// Presentation only, independent of the recorded tool status.
    pub tool_errors: trogonai_harness_contracts::provider::ToolErrorPresentation,
    /// Description policy for registered tools on configured providers.
    pub tool_descriptions: trogonai_harness_contracts::provider::ToolDescriptions,
    /// How the turn answers: how hard, how fast, how much it may be shown.
    pub settings: AgentTurnSettings,
    /// How the person asks the turn to stop.
    pub cancel: CancelToken,
    /// How the person asks a recovering turn to wait rather than stop.
    pub recovery_pause: Option<CancelToken>,
    /// Whether calls are put to a reviewing model before they run.
    pub review_enabled: bool,
    /// What a final answer that ends tool work goes back to the model with,
    /// for a check against the request in a run nobody is watching; `None`
    /// sends nothing back.
    pub finish_review: Option<String>,
    /// The notes the agent keeps for later sessions, when it keeps any: each
    /// turn is shown them and asked to update them before a turn that changed
    /// files ends.
    pub project_notes: Option<crate::project_notes::ProjectNotes>,
    /// The note opening each turn about the project's earlier sessions, with
    /// what the user asked in each, when the agent can search them.
    pub session_history_note: Option<String>,
    /// The project's earlier sessions, when the notes are checked against them
    /// before a new session's first turn. Only read with `project_notes`.
    pub notes_review: Option<std::sync::Arc<[trogonai_harness_session::project_transcripts::ProjectTranscript]>>,
    /// The project, when the run has one.
    pub workspace_root: Option<WorkspaceRoot>,
    /// The directories this run may reach, when the run is scoped.
    pub access_scope: Option<AccessScope>,
    /// Whose words this turn's reviews are weighed against.
    pub authority: RootAuthority,
    /// Where tool results too large to inline are written.
    pub tool_result_dir: Option<PathBuf>,
    /// The child this runtime is, for anything that traces its work.
    pub subagent: Option<NonZeroU64>,
    /// The byte ceilings in force for gathered context.
    pub context_limits: ContextLimits,
    /// When the run stops, for a run with a time limit the model is told about.
    pub run_clock: Option<crate::run_clock::RunClock>,
    /// The task contract this run is held to, read on every step so a contract
    /// activated or tightened mid-turn governs the rest of it.
    pub contract: crate::contract_gate::ContractSlot,
}

impl RuntimeConfig {
    /// A runtime that talks to `gateway` under `cancel`, with nothing else set.
    #[must_use]
    pub fn new(gateway: GatewayTarget, cancel: CancelToken) -> Self {
        Self {
            preamble: SystemPreamble::default(),
            request_policy: RequestPolicy::default(),
            gateway,
            steps: StepBudget::default(),
            turn_tokens: trogonai_harness_config::MaxTurnTokens::Unbounded,
            session_tokens: trogonai_harness_config::MaxSessionTokens::Unbounded,
            history: HistoryStrategy::default(),
            tool_progress: ToolProgressPolicy::default(),
            replies: ReplyPolicy::default(),
            responses: Default::default(),
            prompt_cache_key: None,
            tool_errors: Default::default(),
            tool_descriptions: Default::default(),
            settings: AgentTurnSettings::default(),
            cancel,
            recovery_pause: None,
            review_enabled: false,
            finish_review: None,
            project_notes: None,
            session_history_note: None,
            notes_review: None,
            workspace_root: None,
            access_scope: None,
            authority: RootAuthority::root(),
            tool_result_dir: None,
            subagent: None,
            context_limits: ContextLimits::default(),
            run_clock: None,
            contract: crate::contract_gate::ContractSlot::default(),
        }
    }

    /// The project, as everything downstream wants to be handed it.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        self.workspace_root
            .as_ref()
            .map_or_else(|| Path::new(""), WorkspaceRoot::as_path)
    }
}

#[cfg(test)]
mod tests;
