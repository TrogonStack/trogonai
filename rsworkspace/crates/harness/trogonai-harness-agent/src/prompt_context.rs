//! Assembling the message list one gateway request is built from, and deciding
//! how much of the session's history may go into it.
//!
//! The order is the contract: what is stable enough to cache first, then what
//! changes every turn, then the session's own history, then the prompt being
//! answered, then whatever this turn has already produced. A provider reading
//! it back in that order sees a conversation; in any other order it sees the
//! present before the past.

use serde_json::Value;
use sha2::{Digest, Sha256};
use trogonai_harness_config::provider_prompt::build_provider_prompt_for_compaction_window;
use trogonai_harness_config::{RESPONSE_LANGUAGE_CONTROL, RESPONSE_LANGUAGE_CORRECTION_CONTROL};
use trogonai_harness_gateway::Capabilities;
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_session::history_messages::HistoryBudget;
use trogonai_harness_text::StreamingEstimator;
use trogonai_harness_types::{
    ContextHistoryCut, HistoryTurn, Message, ProviderPromptProjection, ProviderReplay, ProviderSelection, Role,
    ToolExecutionStep,
};

use crate::loop_state::LastWord;
use crate::loop_state::ParentTurnDeliveryState;
use crate::runtime_config::{HistoryStrategy, SystemPreamble};
use crate::runtime_deps::{PreparedParentTurnContext, SurfaceContext};

use crate::constants::{
    COMPACTION_GENERATION_MULTIPLIER, COMPACTION_HIGH_WATER_NUMERATOR, COMPACTION_RATIO_DENOMINATOR,
    COMPACTION_RECENT_DENOMINATOR, COMPACTION_SOFT_CEILING_DENOMINATOR, COMPACTION_SOURCE_REDUCTION_DENOMINATOR,
    COMPACTION_TARGET_DENOMINATOR,
};
pub use crate::constants::{DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS, HISTORY_CONTEXT_BUDGET_WINDOW_DIVISOR};

/// How many tokens of session history this model can afford to be shown.
///
/// The output a request reserves is subtracted first: a window is what the
/// model reads and writes together, so history that fills the part reserved for
/// the answer leaves no answer. A budget never reaches zero, because that would
/// drop history silently rather than visibly.
#[must_use]
pub fn history_context_budget_tokens(capabilities: &Capabilities) -> usize {
    let Some(context_window) = capabilities.context_window() else {
        return DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS;
    };
    let available_input_tokens =
        context_window.get() as usize - crate::request_shape::OutputBudget::of(capabilities).reserved();
    (available_input_tokens / HISTORY_CONTEXT_BUDGET_WINDOW_DIVISOR).max(1)
}

impl HistoryStrategy {
    /// How much of the conversation a turn under this strategy opens with.
    ///
    /// A strategy that reserves part of a window the model does not report
    /// opens like [`Self::Shed`], since there is nothing to reserve it from.
    #[must_use]
    pub fn opening_budget(self, capabilities: &Capabilities) -> HistoryBudget {
        match self {
            Self::Shed => HistoryBudget::of_tokens(history_context_budget_tokens(capabilities)),
            Self::Whole | Self::Summarize { .. } | Self::Fallback { .. } => HistoryBudget::UNLIMITED,
            Self::ReserveTokens(_) => self.high_water_tokens(capabilities).map_or_else(
                || Self::Shed.opening_budget(capabilities),
                |tokens| HistoryBudget::of_tokens(tokens.max(1)),
            ),
        }
    }

    /// How large a request may grow before the turn drops older history
    /// rather than send it, when the strategy ever drops any.
    #[must_use]
    pub fn high_water_tokens(self, capabilities: &Capabilities) -> Option<usize> {
        let usable = usable_input_tokens(capabilities)?;
        match self {
            Self::Shed => Some(usable * COMPACTION_HIGH_WATER_NUMERATOR / COMPACTION_RATIO_DENOMINATOR),
            Self::Whole | Self::Summarize { .. } | Self::Fallback { .. } => None,
            Self::ReserveTokens(reserved) => {
                let window = capabilities.context_window()?.get() as usize;
                Some(window.saturating_sub(reserved as usize).min(usable))
            }
        }
    }

    /// Whether the strategy ever drops older history to fit the window.
    #[must_use]
    pub const fn sheds(self) -> bool {
        !matches!(self, Self::Whole | Self::Summarize { .. } | Self::Fallback { .. })
    }

    /// Recent tokens a summarizing or fallback strategy keeps unsummarized.
    #[must_use]
    pub const fn keep_recent_tokens(self) -> u32 {
        match self {
            Self::Summarize { keep_recent, .. } | Self::Fallback { keep_recent, .. } => keep_recent,
            Self::Shed | Self::Whole | Self::ReserveTokens(_) => 0,
        }
    }

    /// Fallback can include the opening task in the summary of a long first turn.
    pub(crate) const fn includes_active_task(self) -> bool {
        matches!(self, Self::Fallback { .. })
    }

    /// Input usage excludes the text just produced. Fallback counts that text
    /// toward its next threshold, even if the reply reports no output usage.
    pub(crate) fn context_after_reply(self, input: u64, reply: &str) -> u64 {
        match self {
            Self::Fallback { .. } => input.saturating_add((reply.chars().count() as u64).div_ceil(4)),
            _ => input,
        }
    }

    /// Only fallback may trade generation space for recent history. A
    /// request still needs room for a positive reply inside the window.
    pub(crate) fn reduced_output(self, capabilities: &Capabilities, input: usize) -> Option<u32> {
        if !matches!(self, Self::Fallback { .. }) {
            return None;
        }
        let available = capabilities
            .context_window()?
            .get()
            .checked_sub(u32::try_from(input).ok()?)?;
        let cap = crate::request_shape::request_max_output_tokens(capabilities)?.get();
        (available > 0 && available < cap).then_some(available)
    }

    /// Whether this strategy compacts older history before a later model
    /// call of the same turn, once the last request crossed its threshold.
    #[must_use]
    pub const fn compact_before_call(self) -> bool {
        matches!(self, Self::Summarize { .. } | Self::Fallback { .. })
    }

    /// Whether an eligible overflow is recovered by compacting and asking
    /// once more, instead of shedding history.
    #[must_use]
    pub const fn recovers_overflow_by_compact(self) -> bool {
        matches!(self, Self::Summarize { .. } | Self::Fallback { .. })
    }

    /// The input tokens a summarizing or fallback strategy may still send
    /// without compacting, when the model reports a window to measure from.
    /// Compaction starts only after a request takes more than this many
    /// input tokens.
    #[must_use]
    pub fn summary_threshold(self, capabilities: &Capabilities) -> Option<u64> {
        match self {
            Self::Summarize { reserve, .. } | Self::Fallback { reserve, .. } => {
                let window = u64::from(capabilities.context_window()?.get());
                Some(window.saturating_sub(u64::from(reserve)))
            }
            Self::Shed | Self::Whole | Self::ReserveTokens(_) => None,
        }
    }

    /// Whether a turn whose last request took `input_tokens` of input has
    /// its older history summarized. Pi and FreeHand compact only after the
    /// request is past the window less the reserve, not at that mark.
    #[must_use]
    pub fn summarizes_after(self, capabilities: &Capabilities, input_tokens: u64) -> bool {
        self.summary_threshold(capabilities)
            .is_some_and(|threshold| input_tokens > threshold)
    }
}

/// Why a compaction handoff could not be accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompactionHandoffError {
    /// The handoff was empty or only whitespace.
    #[error("compaction handoff is empty")]
    Empty,
    /// The handoff was not valid UTF-8.
    #[error("compaction handoff is not valid UTF-8")]
    Invalid,
    /// The handoff exceeded the token budget it was checked against.
    #[error("compaction handoff exceeds the accepted token budget")]
    TooLarge,
}

/// Checks that a compaction handoff is non-empty UTF-8 and within budget.
///
/// # Errors
///
/// Returns [`CompactionHandoffError`] when the handoff fails any check.
pub fn validate_compaction_handoff(text: &str, accepted_tokens: usize) -> Result<(), CompactionHandoffError> {
    if text
        .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'))
        .is_empty()
    {
        return Err(CompactionHandoffError::Empty);
    }
    let mut estimator = StreamingEstimator::new();
    estimator.consume(text);
    if estimator.estimate().value() as usize > accepted_tokens {
        return Err(CompactionHandoffError::TooLarge);
    }
    Ok(())
}

/// How many tokens of input this model can use beside its reserved output.
///
/// The reservation is exactly the cap the request sends, which is always below
/// the window.
#[must_use]
pub fn usable_input_tokens(capabilities: &Capabilities) -> Option<usize> {
    let context_window = capabilities.context_window()?.get() as usize;
    Some(context_window - crate::request_shape::OutputBudget::of(capabilities).reserved())
}

/// How much input remains once a generation budget is reserved.
#[must_use]
pub fn usable_input_tokens_for_generation(capabilities: &Capabilities, generation_tokens: usize) -> Option<usize> {
    Some(
        capabilities
            .context_window()?
            .get()
            .saturating_sub(generation_tokens as u32) as usize,
    )
}

/// One provider request, split into what may be cached and what may not.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderPrompt {
    /// The system messages a provider may cache across steps.
    pub instructions: Vec<Message>,
    /// The conversation in the order a provider must read it.
    pub messages: Vec<Message>,
}

/// Builds one provider prompt from the pieces a gateway request is made of.
///
/// Stable and ephemeral system messages become instructions; history, the
/// current prompt, and within-turn work become messages.
#[must_use]
pub fn build_provider_prompt(
    stable_prefix: &[Message],
    ephemeral_overlay: &[Message],
    durable_history: &[Message],
    current_user_message: Message,
    within_turn_suffix: &[Message],
) -> ProviderPrompt {
    let mut instructions = Vec::with_capacity(stable_prefix.len() + ephemeral_overlay.len());
    instructions.extend_from_slice(stable_prefix);
    instructions.extend_from_slice(ephemeral_overlay);
    let mut messages = Vec::with_capacity(durable_history.len() + 1 + within_turn_suffix.len());
    messages.extend_from_slice(durable_history);
    messages.push(current_user_message);
    messages.extend_from_slice(within_turn_suffix);
    ProviderPrompt { instructions, messages }
}

/// Builds one provider prompt and splices response-language controls when asked.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_provider_prompt_with_response_language_control(
    stable_prefix: &[Message],
    ephemeral_overlay: &[Message],
    durable_history: &[Message],
    current_user_message: Message,
    within_turn_suffix: &[Message],
    origin: ReviewOrigin,
    enforce_response_language: bool,
    correction_attempted: bool,
    compaction_handoff: Option<&str>,
    compaction_history_tail: &[Message],
    compacted_suffix_len: usize,
) -> ProviderPromptProjection {
    let effective_overlay = if enforce_response_language && origin == ReviewOrigin::Root {
        let mut overlay = ephemeral_overlay.to_vec();
        overlay.push(Message::system(RESPONSE_LANGUAGE_CONTROL.to_owned()));
        overlay
    } else {
        ephemeral_overlay.to_vec()
    };
    let prompt = build_provider_prompt_for_compaction_window(
        stable_prefix,
        &effective_overlay,
        durable_history,
        current_user_message,
        within_turn_suffix,
        compaction_handoff,
        compaction_history_tail,
        compacted_suffix_len,
    );
    let mut messages = prompt.messages;
    if enforce_response_language && origin == ReviewOrigin::Root && correction_attempted {
        messages.push(Message::user(RESPONSE_LANGUAGE_CORRECTION_CONTROL.to_owned()));
    }
    let current_user_index = if compaction_handoff.is_none() {
        durable_history.len()
    } else {
        1 + compaction_history_tail.len()
    };
    let (messages, current_user_index) =
        trogonai_harness_types::context_projection::project_context_notes(&messages, current_user_index);
    ProviderPromptProjection {
        instructions: prompt.instructions,
        messages,
        current_user_index,
    }
}

/// What caused a compaction plan to be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionTrigger {
    /// The context window crossed the automatic threshold.
    Automatic,
    /// The person asked for compaction.
    Manual,
}

/// Whether compaction should run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionDecision {
    /// Nothing to do.
    NoOp,
    /// Compaction should run with the planned budget.
    Compact,
}

/// Inputs for deciding whether and how much to compact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionPlanInput {
    /// What triggered the plan.
    pub trigger: CompactionTrigger,
    /// The model's declared limits.
    pub capabilities: Capabilities,
    /// Measured tokens in the live request.
    pub request_tokens: usize,
    /// Tokens in the source the compaction would summarize.
    pub source_tokens: usize,
    /// Tokens that must stay outside the handoff.
    pub protected_tokens: usize,
    /// Tokens in the newest exchange, for oversized-exchange handling.
    pub newest_exchange_tokens: usize,
}

impl Default for CompactionPlanInput {
    fn default() -> Self {
        Self {
            trigger: CompactionTrigger::Automatic,
            capabilities: Capabilities::default(),
            request_tokens: 0,
            source_tokens: 0,
            protected_tokens: 0,
            newest_exchange_tokens: 0,
        }
    }
}

/// A compaction budget derived from model limits and measured usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPlan {
    /// Whether compaction should run.
    pub decision: CompactionDecision,
    /// Input tokens the model can use beside reserved output.
    pub usable_input_tokens: Option<usize>,
    /// Automatic compaction threshold.
    pub high_water_tokens: Option<usize>,
    /// Session-wide compaction target.
    pub session_target_tokens: Option<usize>,
    /// Handoff size compaction may accept.
    pub accepted_handoff_tokens: Option<usize>,
    /// Output budget reserved for the compaction call.
    pub generation_tokens: Option<usize>,
}

/// Decides whether compaction should run and what budget it gets.
#[must_use]
pub fn plan_compaction(input: CompactionPlanInput) -> CompactionPlan {
    plan_compaction_under(input, HistoryStrategy::Shed)
}

/// [`plan_compaction`], with an automatic trigger at the mark `strategy` sets
/// instead of four fifths of the usable input. A strategy that never drops
/// history never triggers automatically.
#[must_use]
pub fn plan_compaction_under(input: CompactionPlanInput, strategy: HistoryStrategy) -> CompactionPlan {
    let usable = usable_input_tokens(&input.capabilities);
    let high_water = strategy.high_water_tokens(&input.capabilities);
    let session_target = usable.map(|tokens| tokens / COMPACTION_TARGET_DENOMINATOR);
    let should_compact = input.source_tokens > 0
        && match input.trigger {
            CompactionTrigger::Manual => true,
            CompactionTrigger::Automatic => high_water.map(|tokens| input.request_tokens >= tokens).unwrap_or(false),
        };
    if !should_compact {
        return CompactionPlan {
            decision: CompactionDecision::NoOp,
            usable_input_tokens: usable,
            high_water_tokens: high_water,
            session_target_tokens: session_target,
            accepted_handoff_tokens: None,
            generation_tokens: None,
        };
    }

    let source_target = (input.source_tokens).saturating_add(COMPACTION_SOURCE_REDUCTION_DENOMINATOR - 1)
        / COMPACTION_SOURCE_REDUCTION_DENOMINATOR;
    let source_target = source_target.max(1);
    let total_target = session_target.map_or(source_target, |target| target.max(1));
    let soft_ceiling = usable.map_or(total_target.saturating_mul(2), |tokens| {
        tokens / COMPACTION_SOFT_CEILING_DENOMINATOR
    });
    let oversized_exchange = usable.is_some_and(|tokens| {
        input.newest_exchange_tokens > tokens / COMPACTION_RECENT_DENOMINATOR && input.protected_tokens > soft_ceiling
    });
    let request_ceiling = if oversized_exchange {
        usable.unwrap_or(soft_ceiling)
    } else {
        soft_ceiling
    };
    if input.protected_tokens >= request_ceiling {
        return CompactionPlan {
            decision: CompactionDecision::NoOp,
            usable_input_tokens: usable,
            high_water_tokens: high_water,
            session_target_tokens: session_target,
            accepted_handoff_tokens: None,
            generation_tokens: None,
        };
    }
    let accepted = total_target.min(request_ceiling - input.protected_tokens);
    let requested_generation = accepted.saturating_mul(COMPACTION_GENERATION_MULTIPLIER);
    let generation = input
        .capabilities
        .max_output_tokens()
        .map_or(requested_generation, |limit| {
            requested_generation.min(limit.get() as usize)
        });
    CompactionPlan {
        decision: CompactionDecision::Compact,
        usable_input_tokens: usable,
        high_water_tokens: high_water,
        session_target_tokens: session_target,
        accepted_handoff_tokens: Some(accepted),
        generation_tokens: Some(generation),
    }
}

/// How many tokens of recent context a model can afford to retain.
#[must_use]
pub fn recent_context_target(capabilities: &Capabilities, source_tokens: usize) -> usize {
    usable_input_tokens(capabilities).unwrap_or(source_tokens) / COMPACTION_RECENT_DENOMINATOR
}

/// What recent history fits within a token budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetainedContext {
    /// Where the retained prefix ends.
    pub cut: ContextHistoryCut,
    /// Tokens in the newest selected exchange.
    pub newest_exchange_tokens: usize,
    /// Total estimated tokens retained.
    pub estimated_tokens: usize,
}

/// Options for selecting recent context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelectRecentContextOptions<'a> {
    /// When set, replay from other routes is excluded from the estimate.
    pub provider: Option<&'a ProviderSelection>,
    /// When true, a single oversized tool step ends selection instead of being kept.
    pub reject_oversized_tool_step: bool,
}

/// Selects complete execution steps. Payloads are measured, never shortened.
#[must_use]
pub fn select_recent_context(
    history: &[HistoryTurn],
    target: usize,
    input_capacity: Option<usize>,
    options: SelectRecentContextOptions<'_>,
) -> RetainedContext {
    let target = input_capacity.map_or(target, |capacity| target.min(capacity.saturating_sub(1)));
    let mut raw_count = raw_history_turn_count(history);
    let mut selected = ContextHistoryCut {
        turns: raw_count,
        ..ContextHistoryCut::default()
    };
    let mut total = 0usize;
    let mut newest = 0usize;
    let mut selected_any = false;
    let mut index = history.len();
    'history_scan: while index > 0 {
        index -= 1;
        let turn = &history[index];
        if matches!(turn, HistoryTurn::CompactedSummary(_)) {
            continue;
        }
        raw_count -= 1;
        let (user, reply, execution, replay) = match turn {
            HistoryTurn::CompactedSummary(_) => unreachable!(),
            HistoryTurn::Assistant(entry) => (
                entry.user.text.as_str(),
                entry.assistant.as_str(),
                &entry.execution,
                entry.provider_replay.as_ref(),
            ),
            HistoryTurn::Interrupted(entry) => (
                entry.user.text.as_str(),
                entry.assistant.as_deref().unwrap_or(""),
                &entry.execution,
                None,
            ),
        };
        let skills =
            trogonai_harness_types::context_note::named_skill_text(&execution.context_notes).unwrap_or_default();
        let mut base = text_tokens(user)
            .saturating_add(text_tokens(skills))
            .saturating_add(text_tokens(reply))
            .saturating_add(replay_tokens(replay, options.provider))
            .saturating_add(8);
        let mut note_index = execution.context_notes.len();
        let mut steering_index = execution.steering.len();
        let mut external_index = execution.external_observations.len();
        let mut step_index = execution.tool_steps.len();
        if step_index == 0 {
            for entry in &execution.context_notes {
                base = base.saturating_add(text_tokens(&entry.note.render()));
            }
            for entry in &execution.external_observations {
                base = base.saturating_add(external_observation_tokens(&entry.observation));
            }
            for entry in &execution.steering {
                base = base.saturating_add(text_tokens(&entry.text));
                if let Some(prefix) = &entry.assistant_prefix {
                    base = base.saturating_add(text_tokens(prefix));
                }
            }
            if let Some(capacity) = input_capacity
                && !selected_any
                && base >= capacity
            {
                break 'history_scan;
            }
            if selected_any && (raw_count == 0 || total.saturating_add(base) > target) {
                break;
            }
            total = total.saturating_add(base);
            selected = ContextHistoryCut {
                turns: raw_count,
                ..ContextHistoryCut::default()
            };
            if !selected_any {
                newest = total;
            }
            selected_any = true;
            continue;
        }
        while step_index > 0 {
            step_index -= 1;
            let mut cost = base.saturating_add(execution_step_tokens(
                &execution.tool_steps[step_index],
                options.provider,
            ));
            while note_index > 0
                && (step_index == 0 || execution.context_notes[note_index - 1].after_tool_steps > step_index)
            {
                note_index -= 1;
                cost = cost.saturating_add(text_tokens(&execution.context_notes[note_index].note.render()));
            }
            while external_index > 0
                && execution.external_observations[external_index - 1].after_tool_steps >= step_index
            {
                external_index -= 1;
                cost = cost.saturating_add(external_observation_tokens(
                    &execution.external_observations[external_index].observation,
                ));
            }
            let mut next_steering = steering_index;
            while next_steering > 0 && execution.steering[next_steering - 1].after_tool_steps >= step_index {
                next_steering -= 1;
                let entry = &execution.steering[next_steering];
                cost = cost.saturating_add(text_tokens(&entry.text));
                if let Some(prefix) = &entry.assistant_prefix {
                    cost = cost.saturating_add(text_tokens(prefix));
                }
            }
            if !selected_any && options.reject_oversized_tool_step && cost > target {
                break 'history_scan;
            }
            if let Some(capacity) = input_capacity
                && !selected_any
                && cost >= capacity
            {
                break 'history_scan;
            }
            if selected_any && ((raw_count == 0 && step_index == 0) || total.saturating_add(cost) > target) {
                return RetainedContext {
                    cut: selected,
                    newest_exchange_tokens: newest,
                    estimated_tokens: total,
                };
            }
            total = total.saturating_add(cost);
            selected = ContextHistoryCut {
                turns: raw_count,
                tool_steps: step_index,
                steering: next_steering,
                external_observations: external_index,
            };
            if !selected_any {
                newest = total;
            }
            selected_any = true;
            steering_index = next_steering;
            base = 0;
        }
    }
    RetainedContext {
        cut: selected,
        newest_exchange_tokens: newest,
        estimated_tokens: total,
    }
}

fn raw_history_turn_count(history: &[HistoryTurn]) -> usize {
    history
        .iter()
        .filter(|turn| !matches!(turn, HistoryTurn::CompactedSummary(_)))
        .count()
}

fn text_tokens(text: &str) -> usize {
    let mut estimator = StreamingEstimator::new();
    estimator.consume(text);
    estimator.estimate().value() as usize
}

fn external_observation_tokens(
    observation: &trogonai_harness_types::external_observation::ExternalObservation,
) -> usize {
    observation
        .render()
        .map_or_else(|_| text_tokens(&observation.text), |text| text_tokens(&text))
}

fn replay_tokens(replay: Option<&ProviderReplay>, provider: Option<&ProviderSelection>) -> usize {
    let Some(value) = replay else {
        return 0;
    };
    if provider.is_some_and(|selection| !value.matches(selection)) {
        return 0;
    }
    text_tokens(&value.parts_json)
}

fn execution_step_tokens(step: &ToolExecutionStep, provider: Option<&ProviderSelection>) -> usize {
    let mut total = 8usize.saturating_add(replay_tokens(step.provider_replay.as_ref(), provider));
    if let Some(text) = &step.assistant {
        total = total.saturating_add(text_tokens(text));
    }
    for call in &step.tool_calls {
        total = total
            .saturating_add(text_tokens(call.id.as_str()))
            .saturating_add(text_tokens(call.name.as_str()))
            .saturating_add(text_tokens(&call.arguments_json))
            .saturating_add(8);
    }
    for result in &step.tool_results {
        for feedback in &result.permission_feedback {
            total = total.saturating_add(text_tokens(feedback));
        }
        total = total
            .saturating_add(text_tokens(result.call.as_str()))
            .saturating_add(text_tokens(result.tool_name.as_str()))
            .saturating_add(text_tokens(&result.output))
            .saturating_add(8);
    }
    total
}

/// Token cost of a serialized provider request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestCost {
    /// Bytes in the serialized body.
    pub serialized_bytes: usize,
    /// Uncalibrated serialization estimate; non-image usage may replace it.
    pub text_tokens: usize,
    /// When set, visual cost needs applicable usage calibration.
    pub image_identity: Option<[u8; 32]>,
    /// Best estimate of input tokens.
    pub estimated_input_tokens: usize,
}

/// A prior request whose exact usage is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestTokenCalibration {
    /// The request that was measured exactly.
    pub request: RequestCost,
    /// Exact input tokens the provider reported.
    pub exact_input_tokens: usize,
}

impl RequestTokenCalibration {
    /// Whether this calibration applies to another measured request.
    #[must_use]
    pub fn applies(self, cost: RequestCost) -> bool {
        self.request.serialized_bytes != 0
            && self.exact_input_tokens != 0
            && self.request.image_identity == cost.image_identity
    }
}

/// Why a provider request could not be measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MeasurementError {
    /// The body could not be parsed or violated measurement rules.
    #[error("invalid provider request measurement")]
    Invalid,
}

/// Pure provider input used when measuring a serialized request body.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProviderRequestMeasurementInput<'a> {
    /// Conversation messages that may carry images.
    pub messages: &'a [Message],
    /// Verified image snapshots attached to the request.
    pub verified_image_count: usize,
}

impl ProviderRequestMeasurementInput<'_> {
    fn has_images(self) -> bool {
        if self.verified_image_count > 0 {
            return true;
        }
        self.messages.iter().any(|message| match message {
            Message::User { images, .. } => !images.is_empty(),
            Message::ToolResult {
                memory: Some(memory), ..
            } => memory.has_images(),
            Message::ExternalObservation { .. }
            | Message::ContextSnapshot { .. }
            | Message::ContextNote { .. }
            | Message::System { .. }
            | Message::PermissionFeedback { .. }
            | Message::Assistant { .. }
            | Message::ToolResult { memory: None, .. } => false,
        })
    }
}

/// Measures a serialized provider request body.
///
/// Image payloads are transport bytes, not text. Their initial token cost is
/// unknown until usage calibration arrives.
///
/// # Errors
///
/// Returns [`MeasurementError::Invalid`] when the body cannot be measured.
pub fn measure_provider_request(
    body: &str,
    request: ProviderRequestMeasurementInput<'_>,
) -> Result<RequestCost, MeasurementError> {
    if !request.has_images() {
        let tokens = text_tokens(body);
        return Ok(RequestCost {
            serialized_bytes: body.len(),
            text_tokens: tokens,
            image_identity: None,
            estimated_input_tokens: tokens,
        });
    }

    let parsed: Value = serde_json::from_str(body).map_err(|_| MeasurementError::Invalid)?;
    let prompt = parsed.get("prompt");
    let input = parsed.get("input");
    let chat_messages = parsed.get("messages");
    let envelopes = [prompt, input, chat_messages]
        .iter()
        .filter(|envelope| envelope.is_some())
        .count();
    if envelopes > 1 {
        return Err(MeasurementError::Invalid);
    }
    let Some(envelope) = prompt.or(input).or(chat_messages) else {
        let tokens = text_tokens(body);
        return Ok(RequestCost {
            serialized_bytes: body.len(),
            text_tokens: tokens,
            image_identity: None,
            estimated_input_tokens: tokens,
        });
    };
    let messages = envelope.as_array().ok_or(MeasurementError::Invalid)?;
    let use_input_lane = input.is_some();
    let use_chat_lane = chat_messages.is_some();
    let mut estimator = StreamingEstimator::new();
    let mut identity = Sha256::new();
    let mut cursor = 0usize;
    let mut found_image = false;
    for message in messages {
        let carrier = if message.get("role").and_then(Value::as_str).is_some() {
            message.get("content")
        } else if use_input_lane && message.get("type").and_then(Value::as_str) == Some("function_call_output") {
            message.get("output")
        } else {
            None
        };
        let Some(parts) = carrier.and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            let Some(part_type) = part.get("type").and_then(Value::as_str) else {
                continue;
            };
            let media_type = part.get("mediaType").and_then(Value::as_str);
            let detail = part.get("detail").and_then(Value::as_str);
            let payload =
                if (use_input_lane && part_type == "input_image") || (use_chat_lane && part_type == "image_url") {
                    image_url_of(part).ok_or(MeasurementError::Invalid)?
                } else if prompt.is_some()
                    && part_type == "file"
                    && media_type.is_some_and(|value| value.starts_with("image/"))
                {
                    part.get("data")
                        .and_then(Value::as_object)
                        .filter(|data| data.get("type").and_then(Value::as_str) == Some("data"))
                        .and_then(|data| data.get("data"))
                        .and_then(Value::as_str)
                        .ok_or(MeasurementError::Invalid)?
                } else {
                    continue;
                };
            let Some(offset) = body[cursor..].find(payload) else {
                return Err(MeasurementError::Invalid);
            };
            let offset = cursor + offset;
            if offset < cursor || offset + payload.len() > body.len() {
                return Err(MeasurementError::Invalid);
            }
            estimator.consume(&body[cursor..offset]);
            cursor = offset + payload.len();
            for value in [part_type, media_type.unwrap_or(""), detail.unwrap_or(""), payload] {
                identity.update(value.len().to_ne_bytes());
                identity.update(value.as_bytes());
            }
            found_image = true;
        }
    }
    if !found_image {
        for message in request.messages {
            let Some(memory) = message.memory() else {
                continue;
            };
            for image in memory.images() {
                identity.update(image.mime_type.len().to_ne_bytes());
                identity.update(image.mime_type.as_bytes());
                identity.update(image.data.len().to_ne_bytes());
                identity.update(image.data.as_bytes());
                found_image = true;
            }
        }
    }
    estimator.consume(&body[cursor..]);
    let tokens = estimator.estimate().value() as usize;
    Ok(RequestCost {
        serialized_bytes: body.len(),
        text_tokens: tokens,
        image_identity: found_image.then(|| identity.finalize().into()),
        estimated_input_tokens: tokens,
    })
}

fn image_url_of(part: &Value) -> Option<&str> {
    let image_url = part.get("image_url")?;
    image_url.as_str().or_else(|| image_url.get("url")?.as_str())
}

/// Applies a prior exact usage measurement to refine a new estimate.
#[must_use]
pub fn calibrate_provider_request(cost: RequestCost, calibration: RequestTokenCalibration) -> RequestCost {
    if !calibration.applies(cost) {
        return cost;
    }
    let calibrated_tokens = if cost.image_identity.is_some() {
        if cost.text_tokens >= calibration.request.text_tokens {
            calibration
                .exact_input_tokens
                .saturating_add(cost.text_tokens - calibration.request.text_tokens)
        } else {
            calibration
                .exact_input_tokens
                .saturating_sub(calibration.request.text_tokens - cost.text_tokens)
        }
    } else {
        multiply_divide_ceil_saturating(
            cost.serialized_bytes,
            calibration.exact_input_tokens,
            calibration.request.serialized_bytes,
        )
    };
    RequestCost {
        estimated_input_tokens: if cost.image_identity.is_some() {
            cost.text_tokens.max(calibrated_tokens)
        } else {
            calibrated_tokens.max(1)
        },
        ..cost
    }
}

fn multiply_divide_ceil_saturating(value: usize, numerator: usize, denominator: usize) -> usize {
    debug_assert!(denominator != 0);
    let whole = value
        .checked_div(denominator)
        .and_then(|quotient| quotient.checked_mul(numerator))
        .unwrap_or(usize::MAX);
    let remainder_product = value
        .checked_rem(denominator)
        .and_then(|remainder| remainder.checked_mul(numerator))
        .unwrap_or(usize::MAX);
    let partial = remainder_product
        .checked_div(denominator)
        .unwrap_or(usize::MAX)
        .saturating_add(usize::from(
            remainder_product.checked_rem(denominator).is_some_and(|r| r != 0),
        ));
    whole.saturating_add(partial)
}

/// Estimates tokens in messages that would be summarized by compaction.
#[must_use]
pub fn estimate_compaction_source_tokens(messages: &[Message]) -> usize {
    let mut estimator = StreamingEstimator::new();
    for message in messages {
        match message {
            Message::ContextSnapshot { .. } => {}
            Message::ContextNote { note } => estimator.consume(&note.render()),
            Message::ExternalObservation { observation } => estimator.consume(
                &observation
                    .render()
                    .unwrap_or_else(|_| "invalid external observation".to_owned()),
            ),
            Message::System { content } => {
                estimator.consume(Role::System.label());
                estimator.consume(content);
            }
            Message::User { content, .. } => {
                estimator.consume(Role::User.label());
                estimator.consume(content);
            }
            Message::PermissionFeedback {
                content, tool_call_id, ..
            } => {
                estimator.consume(Role::User.label());
                estimator.consume(content);
                if let Some(id) = tool_call_id {
                    estimator.consume(id.as_str());
                }
            }
            Message::Assistant {
                content, tool_calls, ..
            } => {
                estimator.consume(Role::Assistant.label());
                if let Some(text) = content {
                    estimator.consume(text);
                }
                for call in tool_calls {
                    estimator.consume(call.id.as_str());
                    estimator.consume(call.name.as_str());
                    estimator.consume(&call.arguments_json);
                }
            }
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                ..
            } => {
                estimator.consume(Role::Tool.label());
                estimator.consume(tool_call_id.as_str());
                estimator.consume(tool_name.as_str());
                estimator.consume(content);
            }
        }
    }
    estimator.estimate().value() as usize
}

/// The messages one request carries, in the order a provider must read them.
///
/// The overlay is marked uncacheable on the way in. It sits among the system
/// messages a provider would otherwise cache, and caching it would pin a
/// snapshot of the workspace that has already changed by the next turn.
#[must_use]
pub fn build_gateway_messages(
    stable_prefix: &[Message],
    ephemeral_overlay: &[Message],
    durable_history: &[Message],
    current_user_message: Message,
    within_turn_suffix: &[Message],
) -> Vec<Message> {
    let mut messages = Vec::with_capacity(
        stable_prefix.len() + ephemeral_overlay.len() + durable_history.len() + 1 + within_turn_suffix.len(),
    );
    messages.extend_from_slice(stable_prefix);
    messages.extend_from_slice(ephemeral_overlay);
    messages.extend_from_slice(durable_history);
    messages.push(current_user_message);
    messages.extend_from_slice(within_turn_suffix);
    messages
}

/// The system messages one step re-sends, and what re-sending them owes.
///
/// Everything here is rebuilt at every step because everything here can have
/// moved since the last one: which skills the person named by hand, whether
/// recovery has run out of room, what the machine is doing now, and what a
/// parent turn has produced since. The stable prefix is what does not move, and
/// nothing in this overlay belongs there.
#[derive(Debug, Default)]
pub struct StepOverlay {
    pub(crate) context_updates: Vec<Message>,
    pub(crate) runtime_range: std::ops::Range<usize>,
    pub(crate) messages: Vec<Message>,
    parent_turn_delivery: ParentTurnDeliveryState,
}

impl StepOverlay {
    /// Appends runtime guidance this step re-sends, after everything else in the overlay.
    pub fn append_guidance(&mut self, text: String) {
        self.messages.push(runtime_guidance(text));
    }

    /// The messages in request order.
    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Hands over the deliveries carrying this overlay would acknowledge.
    pub fn take_parent_turn_delivery(&mut self) -> ParentTurnDeliveryState {
        std::mem::take(&mut self.parent_turn_delivery)
    }
}

/// Builds the overlay one step re-sends.
///
/// A step that is the turn's last word, because recovery ran out of room or the step budget
/// is spent, is told so before it is told anything else about the machine, so the instruction
/// not to call tools is not buried under a status report.
pub async fn step_overlay(
    preamble: &SystemPreamble,
    last_word: Option<LastWord>,
    surface: &dyn SurfaceContext,
    parent_turn: Option<PreparedParentTurnContext>,
) -> StepOverlay {
    let mut messages = preamble.ephemeral_overlay();
    if let Some(last_word) = last_word {
        messages.push(runtime_guidance(last_word.guidance().to_owned()));
    }
    let runtime_start = messages.len();
    surface.append_current(&mut messages).await;
    let runtime_range = runtime_start..messages.len();
    let parent_turn_delivery = append_parent_turn_context(parent_turn, &mut messages);
    StepOverlay {
        context_updates: Vec::new(),
        runtime_range,
        messages,
        parent_turn_delivery,
    }
}

/// The messages one request carries, and where the prompt sits among them.
///
/// Deriving them here, once, from the pieces the list was built out of is what makes that
/// assertion something the type already answers.
#[derive(Debug, Clone, PartialEq)]
pub struct GatewayRequestMessages {
    statuses: trogonai_harness_types::context_projection::ProjectedStatuses,
    messages: Vec<Message>,
    current_user_message_index: usize,
}

impl GatewayRequestMessages {
    /// Lays out one request, in the order a provider must read it.
    #[must_use]
    pub fn build(
        stable_prefix: &[Message],
        ephemeral_overlay: &[Message],
        durable_history: &[Message],
        current_user_message: Message,
        within_turn_suffix: &[Message],
    ) -> Self {
        Self::project_request(
            stable_prefix,
            ephemeral_overlay,
            durable_history,
            current_user_message,
            within_turn_suffix,
            false,
        )
    }

    pub(crate) fn project_request(
        stable_prefix: &[Message],
        ephemeral_overlay: &[Message],
        durable_history: &[Message],
        current_user_message: Message,
        within_turn_suffix: &[Message],
        omit_superseded_context: bool,
    ) -> Self {
        let (notes, overlay): (Vec<_>, Vec<_>) = ephemeral_overlay
            .iter()
            .cloned()
            .partition(|message| matches!(message, Message::ContextNote { .. }));
        let mut suffix = notes;
        suffix.extend_from_slice(within_turn_suffix);
        if omit_superseded_context {
            let is_snapshot = |message: &Message| {
                matches!(message, Message::ContextNote { note }
                if matches!(note.kind, trogonai_harness_types::context_note::ContextNoteKind::RuntimeContext(_))
                    && note.sources.is_empty())
            };
            if let Some(last) = suffix.iter().rposition(is_snapshot) {
                let mut index = 0;
                suffix.retain(|message| {
                    let keep = index >= last || !is_snapshot(message);
                    index += 1;
                    keep
                });
            }
        }
        let ephemeral_overlay = overlay.as_slice();
        let within_turn_suffix = suffix.as_slice();
        let current = stable_prefix.len() + ephemeral_overlay.len() + durable_history.len();
        let raw = build_gateway_messages(
            stable_prefix,
            ephemeral_overlay,
            durable_history,
            current_user_message,
            within_turn_suffix,
        );
        let (messages, current_user_message_index, statuses) =
            trogonai_harness_types::context_projection::project_with_statuses(&raw, current);
        Self {
            statuses,
            messages,
            current_user_message_index,
        }
    }

    /// Takes up a list laid out elsewhere, already in the order a provider must read it.
    ///
    /// Nothing is projected again, because the list is expected to be what a request carries.
    /// The prompt is taken to sit at `current_user_message_index`, or at the last user message
    /// when the list is shorter than that.
    #[must_use]
    pub fn adopted(messages: Vec<Message>, current_user_message_index: usize) -> Self {
        let current_user_message_index = if current_user_message_index < messages.len() {
            current_user_message_index
        } else {
            messages
                .iter()
                .rposition(|message| matches!(message, Message::User { .. }))
                .unwrap_or(0)
        };
        Self {
            statuses: Default::default(),
            messages,
            current_user_message_index,
        }
    }

    pub(crate) fn with_typed_statuses(&self) -> std::borrow::Cow<'_, [Message]> {
        self.statuses.restore(&self.messages)
    }

    pub(crate) fn project_hook_statuses(mut self) -> Self {
        self.statuses =
            trogonai_harness_types::context_projection::ProjectedStatuses::project_statuses(&mut self.messages);
        self
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        Vec<Message>,
        trogonai_harness_types::context_projection::ProjectedStatuses,
    ) {
        (self.messages, self.statuses)
    }

    /// The messages themselves.
    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Where the prompt this request is answering sits.
    #[must_use]
    pub const fn current_user_message_index(&self) -> usize {
        self.current_user_message_index
    }

    /// The messages, released from the layout.
    #[must_use]
    pub fn into_messages(self) -> Vec<Message> {
        self.messages
    }
}

fn runtime_guidance(text: String) -> Message {
    Message::ContextNote {
        note: trogonai_harness_types::context_note::ContextNote {
            kind: trogonai_harness_types::context_note::ContextNoteKind::RuntimeGuidance,
            sources: Vec::new(),
            text,
        },
    }
}

/// Shows a request what a parent turn produced, and reports what showing it
/// owes.
///
/// A parent turn that produced nothing is not shown at all: an empty system
/// message says nothing to the model and acknowledges deliveries that were
/// never made. The acknowledgements come back rather than being answered here,
/// because whether the request carrying them arrived is not known until it has
/// been sent.
pub fn append_parent_turn_context(
    prepared: Option<PreparedParentTurnContext>,
    messages: &mut Vec<Message>,
) -> ParentTurnDeliveryState {
    let Some(prepared) = prepared else {
        return ParentTurnDeliveryState::default();
    };
    if prepared.content.is_empty() {
        return ParentTurnDeliveryState::default();
    }
    messages.push(runtime_guidance(prepared.content));
    ParentTurnDeliveryState::new(prepared.acknowledgements)
}

#[cfg(test)]
mod tests;
