use trogonai_harness_acp::hosted::{
    ExchangeInfo, FitDecision, FitInput, FitPlan, HostedPolicy, OverflowDecision, OverflowInput, PolicyCapabilities,
    RecoveryAdvice, SummaryAction,
};

use crate::bindings::trogonstack::trogonai::hosted_context_policy as ctx_wit;
use crate::bindings::trogonstack::trogonai::hosted_policy as wit;
use crate::bindings::trogonstack::trogonai::hosted_policy_config as config_wit;

pub(super) struct LauncherPolicy {
    capabilities: PolicyCapabilities,
}

impl LauncherPolicy {
    pub(super) fn new() -> Self {
        let caps = config_wit::capabilities();
        Self {
            capabilities: PolicyCapabilities {
                structured_context: caps.structured_context,
                excerpts: caps.structured_context && caps.excerpts,
            },
        }
    }
}

fn to_wit_exchange(exchange: &ExchangeInfo) -> ctx_wit::ExchangeInfo {
    ctx_wit::ExchangeInfo {
        id: exchange.id,
        message_count: exchange.message_count,
        estimated_tokens: exchange.estimated_tokens,
        tool_pairs: exchange.tool_pairs,
        has_tool_error: exchange.has_tool_error,
        has_images: exchange.has_images,
        tool_names: exchange.tool_names.clone(),
        user_excerpt: exchange.user_excerpt.clone(),
        assistant_excerpt: exchange.assistant_excerpt.clone(),
    }
}

fn from_wit_summary(summary: ctx_wit::SummaryAction) -> SummaryAction {
    match summary {
        ctx_wit::SummaryAction::None => SummaryAction::None,
        ctx_wit::SummaryAction::KeepExisting => SummaryAction::KeepExisting,
        ctx_wit::SummaryAction::Replace(text) => SummaryAction::Replace(text),
    }
}

fn from_wit_plan(plan: ctx_wit::FitPlan) -> FitPlan {
    FitPlan {
        keep_exchanges: plan.keep_exchanges,
        summary: from_wit_summary(plan.summary),
    }
}

impl HostedPolicy for LauncherPolicy {
    fn history_budget(&self, available_tokens: u64, removable_messages: u32) -> Option<u64> {
        wit::history_budget(available_tokens, removable_messages)
    }

    fn recover_overflow(&self, status: u16, removable_messages: u32) -> RecoveryAdvice {
        match wit::recover_overflow(status, removable_messages) {
            wit::RecoveryAdvice::RetryShorter => RecoveryAdvice::RetryShorter,
            wit::RecoveryAdvice::Stop => RecoveryAdvice::Stop,
        }
    }

    fn capabilities(&self) -> PolicyCapabilities {
        self.capabilities
    }

    fn plan_fit(&self, input: &FitInput) -> Option<FitDecision> {
        if !self.capabilities.structured_context {
            return None;
        }
        let wit_input = ctx_wit::FitInput {
            available_tokens: input.available_tokens,
            max_summary_bytes: input.max_summary_bytes,
            max_summary_tokens: input.max_summary_tokens,
            exchanges: input.exchanges.iter().map(to_wit_exchange).collect(),
            already_omitted_exchanges: input.already_omitted_exchanges,
            already_omitted_messages: input.already_omitted_messages,
            has_active_summary: input.has_active_summary,
        };
        match ctx_wit::plan_fit(&wit_input) {
            ctx_wit::FitDecision::Builtin => None,
            ctx_wit::FitDecision::Refuse => Some(FitDecision::Refuse),
            ctx_wit::FitDecision::Budget(budget) => Some(FitDecision::Budget(budget)),
            ctx_wit::FitDecision::Plan(plan) => Some(FitDecision::Plan(from_wit_plan(plan))),
        }
    }

    fn plan_overflow(&self, input: &OverflowInput) -> Option<OverflowDecision> {
        if !self.capabilities.structured_context {
            return None;
        }
        let wit_input = ctx_wit::OverflowInput {
            status: input.status,
            max_summary_bytes: input.max_summary_bytes,
            max_summary_tokens: input.max_summary_tokens,
            exchanges: input.exchanges.iter().map(to_wit_exchange).collect(),
            already_omitted_exchanges: input.already_omitted_exchanges,
            already_omitted_messages: input.already_omitted_messages,
            has_active_summary: input.has_active_summary,
        };
        match ctx_wit::plan_overflow(&wit_input) {
            ctx_wit::OverflowDecision::Builtin => None,
            ctx_wit::OverflowDecision::Stop => Some(OverflowDecision::Stop),
            ctx_wit::OverflowDecision::DropAll(summary) => Some(OverflowDecision::DropAll(from_wit_summary(summary))),
            ctx_wit::OverflowDecision::RetryPlan(plan) => Some(OverflowDecision::RetryPlan(from_wit_plan(plan))),
        }
    }
}

#[test]
fn exchange_metadata_preserves_the_excerpt_grant_and_tool_pairs() {
    let mut exchange = ExchangeInfo {
        id: 7,
        message_count: 4,
        estimated_tokens: 123,
        tool_pairs: 1,
        has_tool_error: true,
        has_images: false,
        tool_names: vec!["read_file".into()],
        user_excerpt: None,
        assistant_excerpt: None,
    };
    let private = to_wit_exchange(&exchange);
    assert_eq!(private.id, 7);
    assert_eq!((private.message_count, private.estimated_tokens), (4, 123));
    assert_eq!(private.tool_pairs, 1);
    assert!(private.has_tool_error && !private.has_images);
    assert_eq!(private.tool_names, ["read_file"]);
    assert_eq!((private.user_excerpt, private.assistant_excerpt), (None, None));
    exchange.user_excerpt = Some("request".into());
    exchange.assistant_excerpt = Some("response".into());
    let granted = to_wit_exchange(&exchange);
    assert_eq!(granted.user_excerpt, exchange.user_excerpt);
    assert_eq!(granted.assistant_excerpt, exchange.assistant_excerpt);
}

#[test]
fn host_plans_keep_exchange_order_and_distinguish_summary_actions() {
    for (wire, summary) in [
        (ctx_wit::SummaryAction::None, SummaryAction::None),
        (ctx_wit::SummaryAction::KeepExisting, SummaryAction::KeepExisting),
        (
            ctx_wit::SummaryAction::Replace("new".into()),
            SummaryAction::Replace("new".into()),
        ),
    ] {
        let plan = from_wit_plan(ctx_wit::FitPlan {
            keep_exchanges: vec![2, 7],
            summary: wire,
        });
        assert_eq!(
            plan,
            FitPlan {
                keep_exchanges: vec![2, 7],
                summary
            }
        );
    }
}

#[test]
fn a_legacy_launcher_never_calls_structured_policy_imports() {
    let policy = LauncherPolicy {
        capabilities: PolicyCapabilities::default(),
    };
    assert!(!policy.capabilities().structured_context);
    let fit = FitInput {
        available_tokens: 1024,
        max_summary_bytes: 128,
        max_summary_tokens: 32,
        exchanges: Vec::new(),
        already_omitted_exchanges: 0,
        already_omitted_messages: 0,
        has_active_summary: false,
    };
    assert_eq!(policy.plan_fit(&fit), None);
    let overflow = OverflowInput {
        status: 413,
        max_summary_bytes: fit.max_summary_bytes,
        max_summary_tokens: fit.max_summary_tokens,
        exchanges: fit.exchanges,
        already_omitted_exchanges: 0,
        already_omitted_messages: 0,
        has_active_summary: false,
    };
    assert_eq!(policy.plan_overflow(&overflow), None);
}
