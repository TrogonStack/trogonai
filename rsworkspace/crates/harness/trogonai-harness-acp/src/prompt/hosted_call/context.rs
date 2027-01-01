//! Only the client-supplied prefix is expendable. The live turn stays intact.

use std::sync::Mutex;

use trogonai_harness_agent::runtime_config::HistoryStrategy;
use trogonai_harness_text::StreamingEstimator;
use trogonai_harness_types::{Message, ToolStatus};

use crate::hosted::{
    COMPACTION_SUMMARY_PREFIX, ExchangeInfo, FitDecision, FitInput, FitPlan, HostedPolicy, MAX_EXCERPT_EXCHANGES,
    MAX_EXCHANGE_EXCERPT_BYTES, MAX_EXCHANGE_TOOL_NAMES, MAX_POLICY_SUMMARY_BYTES, MAX_POLICY_SUMMARY_TOKENS,
    OverflowDecision, OverflowInput, RecoveryAdvice, SummaryAction, is_valid_summary_text, sanitize_excerpt,
};
use crate::prompt_seam::PromptHandles;

#[derive(Clone)]
struct ExchangeRange {
    id: u32,
    start: usize,
    end: usize,
    tokens: usize,
}

impl ExchangeRange {
    const fn message_count(&self) -> usize {
        self.end - self.start
    }
}

struct FitState {
    active: Vec<ExchangeRange>,
    summary: Option<Message>,
    overflow_pending: bool,
    last_injected_len: usize,
    last_omitted_count: usize,
}

impl FitState {
    fn active_messages(&self) -> usize {
        self.active.iter().map(ExchangeRange::message_count).sum()
    }

    fn current_history_tokens(&self) -> usize {
        let exchange_tokens = self
            .active
            .iter()
            .map(|exchange| exchange.tokens)
            .fold(0usize, usize::saturating_add);
        let summary_tokens = self.summary.as_ref().map_or(0, tokens);
        exchange_tokens.saturating_add(summary_tokens)
    }
}

#[derive(Default)]
enum Recovery {
    #[default]
    Unavailable,
    Opening {
        assembled: Vec<Message>,
        history_tokens: usize,
    },
    Approved(Vec<Message>),
}

pub(super) struct ContextFit {
    budget: Option<usize>,
    removable: usize,
    total_exchanges: usize,
    state: Mutex<FitState>,
    recovery: Mutex<Recovery>,
}

fn tokens(value: &impl serde::Serialize) -> usize {
    let Ok(bytes) = serde_json::to_vec(value) else {
        return usize::MAX;
    };
    let mut estimator = StreamingEstimator::new();
    estimator.consume_bytes(&bytes);
    usize::try_from(estimator.estimate().value()).unwrap_or(usize::MAX)
}

fn split_exchanges(history: &[Message], removable: usize) -> Vec<ExchangeRange> {
    let mut exchanges = Vec::new();
    let mut index = 0;
    while index < removable {
        let start = index;
        index += 1;
        while index < removable
            && !(matches!(history[index], Message::User { .. }) && !matches!(history[index - 1], Message::User { .. }))
        {
            index += 1;
        }
        let estimated = history[start..index]
            .iter()
            .map(tokens)
            .fold(0usize, usize::saturating_add);
        let Ok(id) = u32::try_from(exchanges.len()) else {
            break;
        };
        exchanges.push(ExchangeRange {
            id,
            start,
            end: index,
            tokens: estimated,
        });
    }
    exchanges
}

fn build_exchange_infos(
    history: &[Message],
    active: &[ExchangeRange],
    allow_excerpts: bool,
) -> Option<Vec<ExchangeInfo>> {
    let excerpt_start = active.len().saturating_sub(MAX_EXCERPT_EXCHANGES);
    let mut infos = Vec::with_capacity(active.len());
    for (position, range) in active.iter().enumerate() {
        let slice = &history[range.start..range.end];
        let mut tool_pairs = 0u32;
        let mut has_tool_error = false;
        let mut has_images = false;
        let mut tool_names: Vec<String> = Vec::new();
        let mut user_excerpt: Option<String> = None;
        let mut assistant_excerpt: Option<String> = None;
        let include_excerpt = allow_excerpts && position >= excerpt_start;

        for message in slice {
            match message {
                Message::User { content, images } => {
                    if !images.is_empty() {
                        has_images = true;
                    }
                    if include_excerpt && user_excerpt.is_none() {
                        user_excerpt = sanitize_excerpt(content, MAX_EXCHANGE_EXCERPT_BYTES);
                    }
                }
                Message::Assistant {
                    content, tool_calls, ..
                } => {
                    tool_pairs = tool_pairs.saturating_add(u32::try_from(tool_calls.len()).unwrap_or(u32::MAX));
                    for call in tool_calls {
                        let name = call.name.as_str();
                        if tool_names.len() < MAX_EXCHANGE_TOOL_NAMES
                            && !tool_names.iter().any(|existing| existing == name)
                        {
                            tool_names.push(name.to_owned());
                        }
                    }
                    if include_excerpt
                        && let Some(text) = content.as_deref()
                        && let Some(excerpt) = sanitize_excerpt(text, MAX_EXCHANGE_EXCERPT_BYTES)
                    {
                        assistant_excerpt = Some(excerpt);
                    }
                }
                Message::ToolResult { status, memory, .. } => {
                    if *status != ToolStatus::Success {
                        has_tool_error = true;
                    }
                    if memory.as_ref().is_some_and(|memory| memory.has_images()) {
                        has_images = true;
                    }
                }
                _ => {}
            }
        }

        infos.push(ExchangeInfo {
            id: range.id,
            message_count: u32::try_from(range.message_count()).ok()?,
            estimated_tokens: u64::try_from(range.tokens).ok()?,
            tool_pairs,
            has_tool_error,
            has_images,
            tool_names,
            user_excerpt,
            assistant_excerpt,
        });
    }
    Some(infos)
}

fn suffix_fit(
    active: &[ExchangeRange],
    budget: Option<usize>,
    existing_summary: &Option<Message>,
    total_exchanges: usize,
) -> (Vec<ExchangeRange>, Option<Message>) {
    let Some(mut remaining) = budget else {
        return (Vec::new(), None);
    };
    let mut next_summary = None;
    if let Some(summary) = existing_summary
        && let Some(after_summary) = remaining.checked_sub(tokens(summary))
    {
        remaining = after_summary;
        next_summary = Some(summary.clone());
    }
    let mut kept = Vec::new();
    for exchange in active.iter().rev() {
        let Some(left) = remaining.checked_sub(exchange.tokens) else {
            break;
        };
        remaining = left;
        kept.push(exchange.clone());
    }
    kept.reverse();
    if kept.len() == total_exchanges {
        next_summary = None;
    }
    (kept, next_summary)
}

struct PlanLimits {
    total_exchanges: usize,
    max_summary_tokens: usize,
    max_total_tokens: usize,
    require_strict_reduction: bool,
}

fn apply_plan(
    active: &[ExchangeRange],
    existing_summary: Option<&Message>,
    plan: FitPlan,
    limits: PlanLimits,
) -> Option<(Vec<ExchangeRange>, Option<Message>)> {
    let mut kept = Vec::with_capacity(plan.keep_exchanges.len());
    let mut kept_tokens = 0usize;
    let mut previous_id: Option<u32> = None;
    let mut cursor = 0usize;

    for id in plan.keep_exchanges {
        if previous_id.is_some_and(|prev| id <= prev) {
            return None;
        }
        previous_id = Some(id);
        while cursor < active.len() && active[cursor].id < id {
            cursor += 1;
        }
        let exchange = active.get(cursor).filter(|exchange| exchange.id == id)?;
        kept_tokens = kept_tokens.checked_add(exchange.tokens)?;
        kept.push(exchange.clone());
        cursor += 1;
    }

    if limits.require_strict_reduction && kept.len() >= active.len() {
        return None;
    }

    let total_omitted_exchanges = limits.total_exchanges.checked_sub(kept.len())?;
    let next_summary = match plan.summary {
        SummaryAction::None => None,
        SummaryAction::KeepExisting => {
            if total_omitted_exchanges == 0 {
                return None;
            }
            let summary = existing_summary?;
            if tokens(summary) > limits.max_summary_tokens {
                return None;
            }
            Some(summary.clone())
        }
        SummaryAction::Replace(text) => {
            if total_omitted_exchanges == 0 || !is_valid_summary_text(&text, MAX_POLICY_SUMMARY_BYTES) {
                return None;
            }
            let candidate = Message::user(format!("{COMPACTION_SUMMARY_PREFIX}{text}"));
            if tokens(&candidate) > limits.max_summary_tokens {
                return None;
            }
            Some(candidate)
        }
    };

    let summary_tokens = next_summary.as_ref().map_or(0, tokens);
    let total_tokens = kept_tokens.checked_add(summary_tokens)?;
    let within_ceiling = if limits.require_strict_reduction {
        total_tokens < limits.max_total_tokens
    } else {
        total_tokens <= limits.max_total_tokens
    };
    within_ceiling.then_some((kept, next_summary))
}

impl ContextFit {
    pub(super) fn new<T>(handles: &PromptHandles<T>, history: &[Message]) -> Option<Self> {
        let connection = handles.connection.borrow();
        if !connection.hosted.as_ref()?.auto_fit_context {
            return None;
        }
        let settings = handles.session.settings();
        let capabilities = connection.available_capabilities(settings.provider, &settings.model);
        let budget = HistoryStrategy::Shed
            .high_water_tokens(&capabilities)
            .map(|limit| limit.saturating_sub(tokens(&connection.host_tools_manifest)));
        let removable = history
            .iter()
            .rposition(|message| !matches!(message, Message::User { .. }))
            .map_or(0, |last| last + 1);
        let active = split_exchanges(history, removable);
        let total_exchanges = active.len();
        Some(Self {
            budget,
            removable,
            total_exchanges,
            state: Mutex::new(FitState {
                active,
                summary: None,
                overflow_pending: false,
                last_injected_len: history.len(),
                last_omitted_count: 0,
            }),
            recovery: Mutex::default(),
        })
    }

    pub(super) fn last_layout(&self) -> Option<(usize, usize)> {
        let state = self.state.lock().ok()?;
        Some((state.last_injected_len, state.last_omitted_count))
    }

    pub(super) fn fit(
        &self,
        history: &[Message],
        live: &[Message],
        policy: Option<&dyn HostedPolicy>,
    ) -> Option<Vec<Message>> {
        let trailing = &history[self.removable..];
        let trailing_tokens = trailing.iter().map(tokens).fold(0usize, usize::saturating_add);
        let mut state = self.state.lock().ok()?;

        let mut preserve_overflow = false;
        if state.overflow_pending {
            state.overflow_pending = false;
            preserve_overflow = match self.budget {
                Some(limit) => {
                    let exchange_budget = limit.saturating_sub(tokens(&live)).saturating_sub(trailing_tokens);
                    state.current_history_tokens() <= exchange_budget
                }
                None => true,
            };
        }

        if !preserve_overflow && let Some(limit) = self.budget {
            let remaining_after_live = limit.saturating_sub(tokens(&live));
            let exchange_budget = remaining_after_live.saturating_sub(trailing_tokens);
            if state.active.is_empty() {
                if state
                    .summary
                    .as_ref()
                    .is_some_and(|summary| tokens(summary) > exchange_budget)
                {
                    state.summary = None;
                }
            } else if let Some(policy) = policy {
                let capabilities = policy.capabilities();
                let structured = if capabilities.structured_context {
                    let max_summary_tokens = MAX_POLICY_SUMMARY_TOKENS.min(exchange_budget);
                    let exchanges = build_exchange_infos(history, &state.active, capabilities.excerpts)?;
                    let already_omitted_exchanges =
                        u32::try_from(self.total_exchanges.checked_sub(state.active.len())?).ok()?;
                    let already_omitted_messages =
                        u32::try_from(self.removable.checked_sub(state.active_messages())?).ok()?;
                    let input = FitInput {
                        available_tokens: u64::try_from(exchange_budget).ok()?,
                        max_summary_bytes: u32::try_from(MAX_POLICY_SUMMARY_BYTES).ok()?,
                        max_summary_tokens: u64::try_from(max_summary_tokens).ok()?,
                        exchanges,
                        already_omitted_exchanges,
                        already_omitted_messages,
                        has_active_summary: state.summary.is_some(),
                    };
                    policy.plan_fit(&input).map(|decision| (decision, max_summary_tokens))
                } else {
                    None
                };
                match structured {
                    Some((FitDecision::Refuse, _)) => return None,
                    Some((FitDecision::Builtin, _)) => {
                        let (kept, summary) = suffix_fit(
                            &state.active,
                            remaining_after_live.checked_sub(trailing_tokens),
                            &state.summary,
                            self.total_exchanges,
                        );
                        state.active = kept;
                        state.summary = summary;
                    }
                    Some((FitDecision::Budget(advised), _)) => {
                        let capped = usize::try_from(advised)
                            .ok()
                            .filter(|budget| *budget <= exchange_budget)?;
                        let (kept, summary) =
                            suffix_fit(&state.active, Some(capped), &state.summary, self.total_exchanges);
                        state.active = kept;
                        state.summary = summary;
                    }
                    Some((FitDecision::Plan(plan), max_summary_tokens)) => {
                        let (kept, summary) = apply_plan(
                            &state.active,
                            state.summary.as_ref(),
                            plan,
                            PlanLimits {
                                total_exchanges: self.total_exchanges,
                                max_summary_tokens,
                                max_total_tokens: exchange_budget,
                                require_strict_reduction: false,
                            },
                        )?;
                        state.active = kept;
                        state.summary = summary;
                    }
                    None => {
                        let removable_messages = u32::try_from(state.active_messages()).ok()?;
                        let advised =
                            policy.history_budget(u64::try_from(remaining_after_live).ok()?, removable_messages)?;
                        let capped = usize::try_from(advised)
                            .ok()
                            .filter(|budget| *budget <= remaining_after_live)?;
                        let (kept, summary) = suffix_fit(
                            &state.active,
                            capped.checked_sub(trailing_tokens),
                            &state.summary,
                            self.total_exchanges,
                        );
                        state.active = kept;
                        state.summary = summary;
                    }
                }
            } else {
                let (kept, summary) = suffix_fit(
                    &state.active,
                    remaining_after_live.checked_sub(trailing_tokens),
                    &state.summary,
                    self.total_exchanges,
                );
                state.active = kept;
                state.summary = summary;
            }
        }

        let active_messages = state.active_messages();
        let injected_capacity = usize::from(state.summary.is_some()) + active_messages + trailing.len();
        let mut fitted = Vec::with_capacity(injected_capacity);
        if let Some(summary) = &state.summary {
            fitted.push(summary.clone());
        }
        for exchange in &state.active {
            fitted.extend_from_slice(&history[exchange.start..exchange.end]);
        }
        fitted.extend_from_slice(trailing);

        let omitted_count = self.removable.saturating_sub(active_messages);
        state.last_injected_len = fitted.len();
        state.last_omitted_count = omitted_count;
        Some(fitted)
    }

    pub(super) fn remember_opening(&self, assembled: &[Message]) {
        let Ok(state) = self.state.lock() else {
            return;
        };
        if !state.active.is_empty()
            && let Ok(mut recovery) = self.recovery.lock()
        {
            *recovery = Recovery::Opening {
                assembled: assembled.to_vec(),
                history_tokens: state.current_history_tokens(),
            };
        }
    }

    pub(super) fn take_opening(
        &self,
        history: &[Message],
        requests: &crate::hosted::Requests,
        error: &trogonai_harness_contracts::ProviderError,
    ) -> Option<Vec<Message>> {
        let mut recovery = self.recovery.lock().ok()?;
        let Recovery::Opening {
            assembled,
            history_tokens,
        } = std::mem::take(&mut *recovery)
        else {
            return None;
        };
        drop(recovery);

        let status = requests.confirmed_opening_overflow_status(error)?;
        let (active_snapshot, summary_snapshot) = {
            let state = self.state.lock().ok()?;
            if state.active.is_empty() {
                return None;
            }
            (state.active.clone(), state.summary.clone())
        };

        let active_messages: usize = active_snapshot.iter().map(ExchangeRange::message_count).sum();
        let (next_active, next_summary) = if let Some(policy) = requests.policy.as_deref() {
            let capabilities = policy.capabilities();
            let structured = if capabilities.structured_context {
                let max_summary_tokens = MAX_POLICY_SUMMARY_TOKENS.min(history_tokens.saturating_sub(1));
                let exchanges = build_exchange_infos(history, &active_snapshot, capabilities.excerpts)?;
                let already_omitted_exchanges =
                    u32::try_from(self.total_exchanges.checked_sub(active_snapshot.len())?).ok()?;
                let already_omitted_messages = u32::try_from(self.removable.checked_sub(active_messages)?).ok()?;
                let input = OverflowInput {
                    status,
                    max_summary_bytes: u32::try_from(MAX_POLICY_SUMMARY_BYTES).ok()?,
                    max_summary_tokens: u64::try_from(max_summary_tokens).ok()?,
                    exchanges,
                    already_omitted_exchanges,
                    already_omitted_messages,
                    has_active_summary: summary_snapshot.is_some(),
                };
                policy
                    .plan_overflow(&input)
                    .map(|decision| (decision, max_summary_tokens))
            } else {
                None
            };
            match structured {
                Some((OverflowDecision::Stop, _)) => return None,
                Some((OverflowDecision::Builtin, _)) => (Vec::new(), None),
                Some((OverflowDecision::DropAll(summary), max_summary_tokens)) => apply_plan(
                    &active_snapshot,
                    summary_snapshot.as_ref(),
                    FitPlan {
                        keep_exchanges: Vec::new(),
                        summary,
                    },
                    PlanLimits {
                        total_exchanges: self.total_exchanges,
                        max_summary_tokens,
                        max_total_tokens: history_tokens,
                        require_strict_reduction: true,
                    },
                )?,
                Some((OverflowDecision::RetryPlan(plan), max_summary_tokens)) => apply_plan(
                    &active_snapshot,
                    summary_snapshot.as_ref(),
                    plan,
                    PlanLimits {
                        total_exchanges: self.total_exchanges,
                        max_summary_tokens,
                        max_total_tokens: history_tokens,
                        require_strict_reduction: true,
                    },
                )?,
                None => {
                    let removable = u32::try_from(active_messages).ok()?;
                    if policy.recover_overflow(status, removable) != RecoveryAdvice::RetryShorter {
                        return None;
                    }
                    (Vec::new(), None)
                }
            }
        } else {
            (Vec::new(), None)
        };

        if !requests.clear_opening_overflow(status) {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        state.active = next_active;
        state.summary = next_summary;
        state.overflow_pending = true;
        Some(assembled)
    }

    pub(super) fn approve(&self, messages: Vec<Message>) -> Option<()> {
        *self.recovery.lock().ok()? = Recovery::Approved(messages);
        Some(())
    }

    pub(super) fn take_approved(&self) -> Option<Vec<Message>> {
        let mut recovery = self.recovery.lock().ok()?;
        let Recovery::Approved(messages) = std::mem::take(&mut *recovery) else {
            return None;
        };
        Some(messages)
    }
}
