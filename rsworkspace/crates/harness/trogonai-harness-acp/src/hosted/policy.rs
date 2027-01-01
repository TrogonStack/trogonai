//! A launcher may customize the client's opt-in context fitting and compaction.

pub use super::constants::{
    COMPACTION_SUMMARY_PREFIX, MAX_EXCERPT_EXCHANGES, MAX_EXCHANGE_EXCERPT_BYTES, MAX_EXCHANGE_TOOL_NAMES,
    MAX_POLICY_EXCHANGES, MAX_POLICY_SUMMARY_BYTES, MAX_POLICY_SUMMARY_TOKENS,
};

/// Advice after a confirmed opening context overflow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryAdvice {
    /// Surface the original provider failure.
    Stop,
    /// Ask for a new approval with all expendable history removed.
    RetryShorter,
}

/// Host-advertised capabilities for a configured hosted policy.
/// Lets callers skip exchange metadata and excerpt extraction when unused.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PolicyCapabilities {
    /// Whether this policy implements [`HostedPolicy::plan_fit`] and [`HostedPolicy::plan_overflow`].
    pub structured_context: bool,
    /// Whether bounded user/assistant excerpts are opted in for structured calls.
    pub excerpts: bool,
}

/// Summary of one complete, removable exchange in chronological order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExchangeInfo {
    /// Stable chronological exchange identifier within the supplied history.
    pub id: u32,
    /// Number of messages in this exchange.
    pub message_count: u32,
    /// Host-estimated token cost of this exchange.
    pub estimated_tokens: u64,
    /// Complete tool call and result pairs contained in this exchange.
    pub tool_pairs: u32,
    /// Whether any tool result in this exchange failed, was denied or cancelled.
    pub has_tool_error: bool,
    /// Whether any message in this exchange carries inline images.
    pub has_images: bool,
    /// Distinct tool names called in this exchange, capped by the host.
    pub tool_names: Vec<String>,
    /// Bounded UTF-8 user text prefix when launcher excerpts are enabled.
    pub user_excerpt: Option<String>,
    /// Bounded UTF-8 assistant text prefix when launcher excerpts are enabled.
    pub assistant_excerpt: Option<String>,
}

/// Inputs for fitting removable history before a model request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FitInput {
    /// Host token budget remaining for removable exchanges and any summary.
    pub available_tokens: u64,
    /// Maximum UTF-8 bytes allowed for a compaction summary.
    pub max_summary_bytes: u32,
    /// Maximum estimated tokens allowed for a compaction summary.
    pub max_summary_tokens: u64,
    /// Active complete exchanges eligible for selection, oldest first.
    pub exchanges: Vec<ExchangeInfo>,
    /// Exchanges already omitted earlier in this turn.
    pub already_omitted_exchanges: u32,
    /// Supplied history messages already omitted earlier in this turn.
    pub already_omitted_messages: u32,
    /// Whether a bounded summary from an earlier step is currently carried.
    pub has_active_summary: bool,
}

/// Bounded summary action for omitted exchanges.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SummaryAction {
    /// Omit selected exchanges without adding a summary message.
    None,
    /// Keep the previously accepted bounded summary when still valid.
    KeepExisting,
    /// Insert or replace the bounded summary with this text.
    Replace(String),
}

/// Selection of complete exchanges and optional bounded summary for one call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FitPlan {
    /// Strictly increasing IDs from the offered active exchanges to keep.
    pub keep_exchanges: Vec<u32>,
    /// Summary action for omitted exchanges.
    pub summary: SummaryAction,
}

/// Decision for fitting history before transport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FitDecision {
    /// Defer to built-in fitting (or a legacy policy).
    Builtin,
    /// Refuse this model call before transport.
    Refuse,
    /// Apply built-in suffix fitting within this budget ceiling.
    Budget(u64),
    /// Apply an explicit selection of complete exchanges and optional summary.
    Plan(FitPlan),
}

/// Inputs for a confirmed opening overflow (HTTP 400, 413 or 422).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverflowInput {
    /// Confirmed HTTP status (400, 413 or 422).
    pub status: u16,
    /// Maximum UTF-8 bytes allowed for a compaction summary on retry.
    pub max_summary_bytes: u32,
    /// Maximum estimated tokens allowed for a compaction summary on retry.
    pub max_summary_tokens: u64,
    /// Active complete exchanges sent in the overflowing opening request.
    pub exchanges: Vec<ExchangeInfo>,
    /// Exchanges already omitted before the opening request.
    pub already_omitted_exchanges: u32,
    /// Supplied history messages already omitted before the opening request.
    pub already_omitted_messages: u32,
    /// Whether a bounded summary was carried in the opening request.
    pub has_active_summary: bool,
}

/// Decision for the single eligible opening overflow retry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OverflowDecision {
    /// Defer to built-in overflow recovery (or a legacy policy).
    Builtin,
    /// Surface the original provider error.
    Stop,
    /// Drop all remaining active exchanges and ask for fresh approval.
    DropAll(SummaryAction),
    /// Keep a strict subset of active exchanges and ask for fresh approval.
    RetryPlan(FitPlan),
}

/// Checks whether `text` is admissible as a bounded compaction summary body.
#[must_use]
pub fn is_valid_summary_text(text: &str, max_bytes: usize) -> bool {
    if text.len() > max_bytes || text.trim().is_empty() {
        return false;
    }
    !text.chars().any(|character| {
        let allowed_layout = matches!(character, '\n' | '\t');
        (character.is_control() && !allowed_layout)
            || matches!(character, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

/// Produces a sanitized, bounded UTF-8 excerpt for policy inspection.
#[must_use]
pub fn sanitize_excerpt(text: &str, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }
    let mut cleaned = String::with_capacity(text.len().min(max_bytes));
    let mut last_space = true;
    for character in text.chars() {
        let mapped = if matches!(character, '\n' | '\r' | '\t') {
            ' '
        } else if character.is_control() || matches!(character, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            continue;
        } else {
            character
        };
        if mapped == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if cleaned.len() + mapped.len_utf8() > max_bytes {
            break;
        }
        cleaned.push(mapped);
    }
    let trimmed = cleaned.trim_end();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Enforces host bounds on exchange metadata before passing it across a WASM boundary.
pub fn clamp_exchanges(exchanges: &mut [ExchangeInfo], allow_excerpts: bool) {
    let excerpt_start = exchanges.len().saturating_sub(MAX_EXCERPT_EXCHANGES);
    for (index, exchange) in exchanges.iter_mut().enumerate() {
        exchange.tool_names.truncate(MAX_EXCHANGE_TOOL_NAMES);
        if !allow_excerpts || index < excerpt_start {
            exchange.user_excerpt = None;
            exchange.assistant_excerpt = None;
        } else {
            exchange.user_excerpt = exchange
                .user_excerpt
                .as_deref()
                .and_then(|text| sanitize_excerpt(text, MAX_EXCHANGE_EXCERPT_BYTES));
            exchange.assistant_excerpt = exchange
                .assistant_excerpt
                .as_deref()
                .and_then(|text| sanitize_excerpt(text, MAX_EXCHANGE_EXCERPT_BYTES));
        }
    }
}

/// Advice interface for hosted context fitting and opening overflow recovery.
/// ACP retains complete tool pairs, trailing user messages, approvals and export.
pub trait HostedPolicy: Send + Sync {
    /// Return at most the remaining budget, or refuse this call.
    fn history_budget(&self, available_tokens: u64, removable_messages: u32) -> Option<u64>;

    /// Veto or retain the single native recovery opportunity.
    fn recover_overflow(&self, status: u16, removable_messages: u32) -> RecoveryAdvice;

    /// Reports active policy capabilities so the host can short-circuit
    /// exchange metadata and excerpt extraction on default or legacy paths.
    fn capabilities(&self) -> PolicyCapabilities {
        PolicyCapabilities::default()
    }

    /// Structured exchange selection and bounded compaction before transport.
    /// Returning `None` delegates to [`Self::history_budget`] and built-in suffix fitting.
    fn plan_fit(&self, _input: &FitInput) -> Option<FitDecision> {
        None
    }

    /// Structured opening overflow recovery planning.
    /// Returning `None` delegates to [`Self::recover_overflow`].
    fn plan_overflow(&self, _input: &OverflowInput) -> Option<OverflowDecision> {
        None
    }
}
