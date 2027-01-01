//! Each decision runs in a fresh, metered instance with no imports.

use std::io::Read;
use std::path::Path;

use trogonai_harness_acp::hosted::{
    ExchangeInfo, FitDecision, FitInput, FitPlan, HostedPolicy, MAX_POLICY_EXCHANGES, MAX_POLICY_SUMMARY_BYTES,
    OverflowDecision, OverflowInput, PolicyCapabilities, RecoveryAdvice, SummaryAction, clamp_exchanges,
};
use trogonai_harness_tool_roles::metered_engine;
use wasmtime::component::{Component, Linker};
use wasmtime::{Engine, Store, StoreLimits};

use super::bindings::trogonstack::trogonai::hosted_context_policy as bridge_context;
use super::bindings::trogonstack::trogonai::hosted_policy as bridge_legacy;
use super::bindings::trogonstack::trogonai::hosted_policy_config as bridge_config;
use super::constants::{HOSTED_CONTEXT_POLICY, HOSTED_POLICY, POLICY_BYTES, POLICY_FUEL, POLICY_HOSTCALL_FUEL};
use super::{HostedState, ResourceBudget};

#[allow(missing_docs)]
mod bindings;
#[allow(missing_docs)]
mod context_bindings;

use bindings::exports::trogonstack::trogonai::hosted_policy as guest_legacy;
use bindings::{HostedPolicyPlugin, HostedPolicyPluginPre};
use context_bindings::exports::trogonstack::trogonai::hosted_context_policy as guest_context;
use context_bindings::{HostedContextPolicyPlugin, HostedContextPolicyPluginPre};

enum PreparedPolicy {
    Legacy(HostedPolicyPluginPre<StoreLimits>),
    Context(HostedContextPolicyPluginPre<StoreLimits>),
}

/// A launcher's isolated history, compaction and overflow advisor.
pub struct HostedPolicyComponent {
    engine: Engine,
    prepared: PreparedPolicy,
    excerpts: bool,
}

impl HostedPolicyComponent {
    /// Loads a binary component from a launcher-selected absolute path.
    ///
    /// Accepts either a `hosted-context-policy-plugin` or a legacy
    /// `hosted-policy-plugin` component with no imports.
    ///
    /// # Errors
    /// Refuses oversized components, imports or missing policy exports.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        anyhow::ensure!(path.is_absolute(), "expected an absolute component path");
        anyhow::ensure!(path.is_file(), "expected a regular policy file");
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(POLICY_BYTES + 1)
            .read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() as u64 <= POLICY_BYTES, "policy file too large");
        let engine = metered_engine()?;
        let component = Component::from_binary(&engine, &bytes)?;
        anyhow::ensure!(
            component.component_type().imports(&engine).next().is_none(),
            "policy imports are forbidden"
        );
        let world = component.component_type();
        let pre = Linker::new(&engine).instantiate_pre(&component)?;
        let prepared = if world.get_export(&engine, HOSTED_CONTEXT_POLICY).is_some() {
            PreparedPolicy::Context(HostedContextPolicyPluginPre::new(pre)?)
        } else if world.get_export(&engine, HOSTED_POLICY).is_some() {
            PreparedPolicy::Legacy(HostedPolicyPluginPre::new(pre)?)
        } else {
            anyhow::bail!("policy component must export hosted-policy or hosted-context-policy");
        };
        Ok(Self {
            engine,
            prepared,
            excerpts: false,
        })
    }

    /// Opts into passing bounded, sanitized user/assistant excerpts to a
    /// `hosted-context-policy-plugin`. Disabled by default.
    #[must_use]
    pub const fn with_excerpts(mut self, enabled: bool) -> Self {
        self.excerpts = enabled;
        self
    }

    /// Whether bounded text excerpts are enabled for this policy component.
    #[must_use]
    pub const fn excerpts_enabled(&self) -> bool {
        self.excerpts
    }

    /// Whether this component exports the structured `hosted-context-policy` interface.
    #[must_use]
    pub const fn is_context_policy(&self) -> bool {
        matches!(self.prepared, PreparedPolicy::Context(_))
    }

    fn fresh_store(&self) -> Option<Store<StoreLimits>> {
        let limits = ResourceBudget {
            memory_bytes: 16 * 1024 * 1024,
            memories: 2,
            instances: 8,
            tables: 8,
            table_elements: 1 << 14,
        };
        let mut store = Store::new(&self.engine, limits.store_limits());
        store.limiter(|limits| limits);
        store.set_fuel(POLICY_FUEL).ok()?;
        store.set_hostcall_fuel(POLICY_HOSTCALL_FUEL);
        Some(store)
    }

    fn legacy_instance(&self) -> Option<(Store<StoreLimits>, HostedPolicyPlugin)> {
        let PreparedPolicy::Legacy(prepared) = &self.prepared else {
            return None;
        };
        let mut store = self.fresh_store()?;
        let plugin = prepared.instantiate(&mut store).ok()?;
        Some((store, plugin))
    }

    fn context_instance(&self) -> Option<(Store<StoreLimits>, HostedContextPolicyPlugin)> {
        let PreparedPolicy::Context(prepared) = &self.prepared else {
            return None;
        };
        let mut store = self.fresh_store()?;
        let plugin = prepared.instantiate(&mut store).ok()?;
        Some((store, plugin))
    }
}

impl HostedPolicy for HostedPolicyComponent {
    fn history_budget(&self, available_tokens: u64, removable_messages: u32) -> Option<u64> {
        match &self.prepared {
            PreparedPolicy::Legacy(_) => {
                let (mut store, plugin) = self.legacy_instance()?;
                plugin
                    .trogonstack_trogonai_hosted_policy()
                    .call_history_budget(&mut store, available_tokens, removable_messages)
                    .ok()
                    .flatten()
                    .filter(|budget| *budget <= available_tokens)
            }
            PreparedPolicy::Context(_) => Some(available_tokens),
        }
    }

    fn recover_overflow(&self, status: u16, removable_messages: u32) -> RecoveryAdvice {
        match &self.prepared {
            PreparedPolicy::Legacy(_) => {
                if let Some((mut store, plugin)) = self.legacy_instance()
                    && let Ok(guest_legacy::RecoveryAdvice::RetryShorter) = plugin
                        .trogonstack_trogonai_hosted_policy()
                        .call_recover_overflow(&mut store, status, removable_messages)
                {
                    RecoveryAdvice::RetryShorter
                } else {
                    RecoveryAdvice::Stop
                }
            }
            PreparedPolicy::Context(_) => RecoveryAdvice::RetryShorter,
        }
    }

    fn plan_fit(&self, input: &FitInput) -> Option<FitDecision> {
        if !self.is_context_policy() {
            return None;
        }
        if input.exchanges.len() > MAX_POLICY_EXCHANGES {
            return Some(FitDecision::Refuse);
        }
        let mut exchanges = input.exchanges.clone();
        clamp_exchanges(&mut exchanges, self.excerpts);
        let wit_input = guest_context::FitInput {
            available_tokens: input.available_tokens,
            max_summary_bytes: input
                .max_summary_bytes
                .min(u32::try_from(MAX_POLICY_SUMMARY_BYTES).unwrap_or(u32::MAX)),
            max_summary_tokens: input.max_summary_tokens,
            exchanges: exchanges.into_iter().map(to_guest_exchange).collect(),
            already_omitted_exchanges: input.already_omitted_exchanges,
            already_omitted_messages: input.already_omitted_messages,
            has_active_summary: input.has_active_summary,
        };
        let Some((mut store, plugin)) = self.context_instance() else {
            return Some(FitDecision::Refuse);
        };
        let Ok(decision) = plugin
            .trogonstack_trogonai_hosted_context_policy()
            .call_plan_fit(&mut store, &wit_input)
        else {
            return Some(FitDecision::Refuse);
        };
        let mapped = match decision {
            guest_context::FitDecision::Builtin => FitDecision::Builtin,
            guest_context::FitDecision::Refuse => FitDecision::Refuse,
            guest_context::FitDecision::Budget(budget) if budget <= input.available_tokens => {
                FitDecision::Budget(budget)
            }
            guest_context::FitDecision::Budget(_) => FitDecision::Refuse,
            guest_context::FitDecision::Plan(plan) => match from_guest_plan(plan, input.exchanges.len()) {
                Some(plan) => FitDecision::Plan(plan),
                None => FitDecision::Refuse,
            },
        };
        Some(mapped)
    }

    fn plan_overflow(&self, input: &OverflowInput) -> Option<OverflowDecision> {
        if !self.is_context_policy() {
            return None;
        }
        if input.exchanges.len() > MAX_POLICY_EXCHANGES {
            return Some(OverflowDecision::Stop);
        }
        let mut exchanges = input.exchanges.clone();
        clamp_exchanges(&mut exchanges, self.excerpts);
        let wit_input = guest_context::OverflowInput {
            status: input.status,
            max_summary_bytes: input
                .max_summary_bytes
                .min(u32::try_from(MAX_POLICY_SUMMARY_BYTES).unwrap_or(u32::MAX)),
            max_summary_tokens: input.max_summary_tokens,
            exchanges: exchanges.into_iter().map(to_guest_exchange).collect(),
            already_omitted_exchanges: input.already_omitted_exchanges,
            already_omitted_messages: input.already_omitted_messages,
            has_active_summary: input.has_active_summary,
        };
        let Some((mut store, plugin)) = self.context_instance() else {
            return Some(OverflowDecision::Stop);
        };
        let Ok(decision) = plugin
            .trogonstack_trogonai_hosted_context_policy()
            .call_plan_overflow(&mut store, &wit_input)
        else {
            return Some(OverflowDecision::Stop);
        };
        let mapped = match decision {
            guest_context::OverflowDecision::Builtin => OverflowDecision::Builtin,
            guest_context::OverflowDecision::Stop => OverflowDecision::Stop,
            guest_context::OverflowDecision::DropAll(summary) => match from_guest_summary(summary) {
                Some(summary) => OverflowDecision::DropAll(summary),
                None => OverflowDecision::Stop,
            },
            guest_context::OverflowDecision::RetryPlan(plan) => match from_guest_plan(plan, input.exchanges.len()) {
                Some(plan) => OverflowDecision::RetryPlan(plan),
                None => OverflowDecision::Stop,
            },
        };
        Some(mapped)
    }

    fn capabilities(&self) -> PolicyCapabilities {
        PolicyCapabilities {
            structured_context: self.is_context_policy(),
            excerpts: self.is_context_policy() && self.excerpts,
        }
    }
}

fn to_guest_exchange(exchange: ExchangeInfo) -> guest_context::ExchangeInfo {
    guest_context::ExchangeInfo {
        id: exchange.id,
        message_count: exchange.message_count,
        estimated_tokens: exchange.estimated_tokens,
        tool_pairs: exchange.tool_pairs,
        has_tool_error: exchange.has_tool_error,
        has_images: exchange.has_images,
        tool_names: exchange.tool_names,
        user_excerpt: exchange.user_excerpt,
        assistant_excerpt: exchange.assistant_excerpt,
    }
}

fn from_guest_summary(summary: guest_context::SummaryAction) -> Option<SummaryAction> {
    match summary {
        guest_context::SummaryAction::None => Some(SummaryAction::None),
        guest_context::SummaryAction::KeepExisting => Some(SummaryAction::KeepExisting),
        guest_context::SummaryAction::Replace(text) => {
            (text.len() <= MAX_POLICY_SUMMARY_BYTES).then_some(SummaryAction::Replace(text))
        }
    }
}

fn from_guest_plan(plan: guest_context::FitPlan, max_exchanges: usize) -> Option<FitPlan> {
    if plan.keep_exchanges.len() > max_exchanges {
        return None;
    }
    Some(FitPlan {
        keep_exchanges: plan.keep_exchanges,
        summary: from_guest_summary(plan.summary)?,
    })
}

fn from_bridge_exchange(exchange: bridge_context::ExchangeInfo) -> ExchangeInfo {
    ExchangeInfo {
        id: exchange.id,
        message_count: exchange.message_count,
        estimated_tokens: exchange.estimated_tokens,
        tool_pairs: exchange.tool_pairs,
        has_tool_error: exchange.has_tool_error,
        has_images: exchange.has_images,
        tool_names: exchange.tool_names,
        user_excerpt: exchange.user_excerpt,
        assistant_excerpt: exchange.assistant_excerpt,
    }
}

fn to_bridge_summary(summary: SummaryAction) -> bridge_context::SummaryAction {
    match summary {
        SummaryAction::None => bridge_context::SummaryAction::None,
        SummaryAction::KeepExisting => bridge_context::SummaryAction::KeepExisting,
        SummaryAction::Replace(text) => bridge_context::SummaryAction::Replace(text),
    }
}

fn to_bridge_plan(plan: FitPlan) -> bridge_context::FitPlan {
    bridge_context::FitPlan {
        keep_exchanges: plan.keep_exchanges,
        summary: to_bridge_summary(plan.summary),
    }
}

impl bridge_legacy::Host for HostedState {
    fn history_budget(&mut self, available_tokens: u64, removable_messages: u32) -> Option<u64> {
        self.policy.as_ref().map_or(Some(available_tokens), |policy| {
            policy.history_budget(available_tokens, removable_messages)
        })
    }

    fn recover_overflow(&mut self, status: u16, removable_messages: u32) -> bridge_legacy::RecoveryAdvice {
        match self.policy.as_ref().map_or(RecoveryAdvice::RetryShorter, |policy| {
            policy.recover_overflow(status, removable_messages)
        }) {
            RecoveryAdvice::Stop => bridge_legacy::RecoveryAdvice::Stop,
            RecoveryAdvice::RetryShorter => bridge_legacy::RecoveryAdvice::RetryShorter,
        }
    }
}

impl bridge_config::Host for HostedState {
    fn capabilities(&mut self) -> bridge_config::PolicyCapabilities {
        match self.policy.as_deref() {
            Some(policy) if policy.is_context_policy() => bridge_config::PolicyCapabilities {
                structured_context: true,
                excerpts: policy.excerpts_enabled(),
            },
            _ => bridge_config::PolicyCapabilities {
                structured_context: false,
                excerpts: false,
            },
        }
    }
}

impl bridge_context::Host for HostedState {
    fn plan_fit(&mut self, input: bridge_context::FitInput) -> bridge_context::FitDecision {
        let Some(policy) = self.policy.as_deref().filter(|policy| policy.is_context_policy()) else {
            return bridge_context::FitDecision::Builtin;
        };
        let acp_input = FitInput {
            available_tokens: input.available_tokens,
            max_summary_bytes: input.max_summary_bytes,
            max_summary_tokens: input.max_summary_tokens,
            exchanges: input.exchanges.into_iter().map(from_bridge_exchange).collect(),
            already_omitted_exchanges: input.already_omitted_exchanges,
            already_omitted_messages: input.already_omitted_messages,
            has_active_summary: input.has_active_summary,
        };
        match policy.plan_fit(&acp_input) {
            Some(FitDecision::Builtin) => bridge_context::FitDecision::Builtin,
            Some(FitDecision::Refuse) | None => bridge_context::FitDecision::Refuse,
            Some(FitDecision::Budget(budget)) => bridge_context::FitDecision::Budget(budget),
            Some(FitDecision::Plan(plan)) => bridge_context::FitDecision::Plan(to_bridge_plan(plan)),
        }
    }

    fn plan_overflow(&mut self, input: bridge_context::OverflowInput) -> bridge_context::OverflowDecision {
        let Some(policy) = self.policy.as_deref().filter(|policy| policy.is_context_policy()) else {
            return bridge_context::OverflowDecision::Builtin;
        };
        let acp_input = OverflowInput {
            status: input.status,
            max_summary_bytes: input.max_summary_bytes,
            max_summary_tokens: input.max_summary_tokens,
            exchanges: input.exchanges.into_iter().map(from_bridge_exchange).collect(),
            already_omitted_exchanges: input.already_omitted_exchanges,
            already_omitted_messages: input.already_omitted_messages,
            has_active_summary: input.has_active_summary,
        };
        match policy.plan_overflow(&acp_input) {
            Some(OverflowDecision::Builtin) => bridge_context::OverflowDecision::Builtin,
            Some(OverflowDecision::Stop) | None => bridge_context::OverflowDecision::Stop,
            Some(OverflowDecision::DropAll(summary)) => {
                bridge_context::OverflowDecision::DropAll(to_bridge_summary(summary))
            }
            Some(OverflowDecision::RetryPlan(plan)) => {
                bridge_context::OverflowDecision::RetryPlan(to_bridge_plan(plan))
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/hosted_acp/policy_fixture.rs"]
mod policy_fixture;

#[cfg(test)]
fn offline_host() -> anyhow::Result<HostedState> {
    let registry = trogonai_harness_config::Registry::parse_json(
        r#"{"localproxy":{"protocol":"openai-chat-completions","base_url":"http://127.0.0.1:9/v1",
        "auth":{"type":"bearer","env":"TEST_PROXY_KEY"},"model_metadata":{"m":{"context_window":128000}}}}"#,
    )?;
    let model = super::HostedModel::new(
        &registry.definitions[0],
        &trogonai_harness_types::Credential::new("unused")?,
        super::Arc::new(trogonai_harness_host::memory::OfflineTransport),
    )?;
    Ok(HostedState {
        wasi: super::WasiCtxBuilder::new().build(),
        table: super::ResourceTable::new(),
        limits: ResourceBudget::default().store_limits(),
        model: super::Arc::new(model),
        hook: None,
        policy: None,
        admission: super::Arc::default(),
        deadline: super::HostedLimits::default().deadline()?,
    })
}

#[test]
fn the_history_bridge_preserves_defaults_but_never_expands_the_budget_or_retries_a_trap() -> anyhow::Result<()> {
    let mut state = offline_host()?;
    assert_eq!(bridge_legacy::Host::history_budget(&mut state, 512, 4), Some(512));
    assert!(matches!(
        bridge_legacy::Host::recover_overflow(&mut state, 413, 4),
        bridge_legacy::RecoveryAdvice::RetryShorter
    ));
    let legacy = policy_fixture::policy("i64.const 128", "local.get 0 i32.const 413 i32.eq");
    state.policy = Some(super::Arc::new(legacy));
    assert!(!bridge_config::Host::capabilities(&mut state).structured_context);
    assert_eq!(bridge_legacy::Host::history_budget(&mut state, 512, 4), Some(128));
    assert_eq!(bridge_legacy::Host::history_budget(&mut state, 64, 4), None);
    assert!(matches!(
        bridge_legacy::Host::recover_overflow(&mut state, 413, 4),
        bridge_legacy::RecoveryAdvice::RetryShorter
    ));
    assert!(matches!(
        bridge_legacy::Host::recover_overflow(&mut state, 400, 4),
        bridge_legacy::RecoveryAdvice::Stop
    ));
    state.policy = Some(super::Arc::new(policy_fixture::policy("unreachable", "unreachable")));
    assert_eq!(bridge_legacy::Host::history_budget(&mut state, 512, 4), None);
    assert!(matches!(
        bridge_legacy::Host::recover_overflow(&mut state, 413, 4),
        bridge_legacy::RecoveryAdvice::Stop
    ));
    Ok(())
}

#[test]
fn the_context_bridge_preserves_plan_ids_and_stops_on_invalid_guest_decisions() -> anyhow::Result<()> {
    let mut state = offline_host()?;
    let exchange = bridge_context::ExchangeInfo {
        id: 4,
        message_count: 2,
        estimated_tokens: 40,
        tool_pairs: 0,
        has_tool_error: false,
        has_images: false,
        tool_names: Vec::new(),
        user_excerpt: Some("a prompt".into()),
        assistant_excerpt: None,
    };
    let fit = bridge_context::FitInput {
        available_tokens: 256,
        max_summary_bytes: 512,
        max_summary_tokens: 128,
        exchanges: vec![exchange.clone()],
        already_omitted_exchanges: 1,
        already_omitted_messages: 2,
        has_active_summary: true,
    };
    let overflow = bridge_context::OverflowInput {
        status: 413,
        max_summary_bytes: 512,
        max_summary_tokens: 128,
        exchanges: vec![exchange],
        already_omitted_exchanges: 1,
        already_omitted_messages: 2,
        has_active_summary: true,
    };
    let decisions = |host: &mut HostedState| {
        (
            bridge_context::Host::plan_fit(host, fit.clone()),
            bridge_context::Host::plan_overflow(host, overflow.clone()),
        )
    };
    assert!(matches!(
        decisions(&mut state),
        (
            bridge_context::FitDecision::Builtin,
            bridge_context::OverflowDecision::Builtin
        )
    ));
    let builtin = policy_fixture::context_policy("", "i32.const 0", "i32.const 0");
    state.policy = Some(super::Arc::new(builtin));
    assert!(matches!(
        decisions(&mut state),
        (
            bridge_context::FitDecision::Builtin,
            bridge_context::OverflowDecision::Builtin
        )
    ));
    let oversized = vec![fit.exchanges[0].clone(); MAX_POLICY_EXCHANGES + 1];
    assert!(matches!(
        bridge_context::Host::plan_fit(
            &mut state,
            bridge_context::FitInput {
                exchanges: oversized.clone(),
                ..fit.clone()
            }
        ),
        bridge_context::FitDecision::Refuse
    ));
    assert!(matches!(
        bridge_context::Host::plan_overflow(
            &mut state,
            bridge_context::OverflowInput {
                exchanges: oversized,
                ..overflow.clone()
            }
        ),
        bridge_context::OverflowDecision::Stop
    ));
    // The canonical ABI places the plan payload at byte 8 for fit and byte 4 for overflow.
    let plan = policy_fixture::context_policy(
        r#"(data (i32.const 128) "\04\00\00\00") (data (i32.const 160) "prior")"#,
        "(i32.store8 (i32.const 0) (i32.const 3))
         (i32.store (i32.const 8) (i32.const 128))
         (i32.store (i32.const 12) (i32.const 1))
         (i32.store8 (i32.const 16) (i32.const 2))
         (i32.store (i32.const 20) (i32.const 160))
         (i32.store (i32.const 24) (i32.const 5)) i32.const 0",
        "(i32.store8 (i32.const 0) (i32.const 3))
         (i32.store8 (i32.const 12) (i32.const 1)) i32.const 0",
    )
    .with_excerpts(true);
    assert!(plan.capabilities().excerpts);
    assert_eq!(plan.history_budget(512, 4), Some(512));
    assert_eq!(plan.recover_overflow(413, 4), RecoveryAdvice::RetryShorter);
    state.policy = Some(super::Arc::new(plan));
    let caps = bridge_config::Host::capabilities(&mut state);
    assert!(caps.structured_context && caps.excerpts);
    let (selected, recovery) = decisions(&mut state);
    assert!(matches!(selected, bridge_context::FitDecision::Plan(plan)
        if plan.keep_exchanges == [4] && matches!(&plan.summary, bridge_context::SummaryAction::Replace(text) if text == "prior")));
    assert!(matches!(recovery, bridge_context::OverflowDecision::RetryPlan(plan)
        if plan.keep_exchanges.is_empty() && matches!(plan.summary, bridge_context::SummaryAction::KeepExisting)));
    let budget = policy_fixture::context_policy(
        "",
        "(i32.store8 (i32.const 0) (i32.const 2)) (i64.store (i32.const 8) (local.get 0)) i32.const 0",
        "(i32.store8 (i32.const 0) (i32.const 2)) i32.const 0",
    );
    state.policy = Some(super::Arc::new(budget));
    assert!(matches!(
        decisions(&mut state),
        (
            bridge_context::FitDecision::Budget(256),
            bridge_context::OverflowDecision::DropAll(bridge_context::SummaryAction::None)
        )
    ));
    let oversized_summary = format!(
        "(i32.store8 (i32.const 0) (i32.const 2)) (i32.store8 (i32.const 4) (i32.const 2))
         (i32.store (i32.const 8) (i32.const 16384)) (i32.store (i32.const 12) (i32.const {})) i32.const 0",
        MAX_POLICY_SUMMARY_BYTES + 1,
    );
    for (fit_body, overflow_body) in [
        ("unreachable", "unreachable"),
        (
            "(i32.store8 (i32.const 0) (i32.const 1)) i32.const 0",
            "(i32.store8 (i32.const 0) (i32.const 1)) i32.const 0",
        ),
        (
            "(i32.store8 (i32.const 0) (i32.const 3)) (i32.store (i32.const 12) (i32.const 2)) i32.const 0",
            oversized_summary.as_str(),
        ),
        (
            "(i32.store8 (i32.const 0) (i32.const 2)) (i64.store (i32.const 8) (i64.const 257)) i32.const 0",
            "(i32.store8 (i32.const 0) (i32.const 3)) (i32.store (i32.const 8) (i32.const 2)) i32.const 0",
        ),
    ] {
        state.policy = Some(super::Arc::new(policy_fixture::context_policy(
            "",
            fit_body,
            overflow_body,
        )));
        assert!(matches!(
            decisions(&mut state),
            (
                bridge_context::FitDecision::Refuse,
                bridge_context::OverflowDecision::Stop
            )
        ));
    }
    Ok(())
}

#[test]
fn the_launcher_rejects_incompatible_imports_before_serving_a_turn() -> anyhow::Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), wat::parse_str(r#"(component (import "network" (func)))"#)?)?;
    assert!(HostedPolicyComponent::load(file.path()).is_err());
    std::fs::write(file.path(), wat::parse_str("(component)")?)?;
    assert!(HostedPolicyComponent::load(file.path()).is_err());
    let guest = super::HostedGuest::from_path(file.path(), None)?;
    assert!(
        guest
            .with_policy(policy_fixture::policy("local.get 0", "i32.const 0"))
            .is_err()
    );
    let source = format!(
        r#"(component
        (import "{HOSTED_CONTEXT_POLICY}" (instance (export "plan-fit" (func)) (export "plan-overflow" (func)))))"#
    );
    std::fs::write(file.path(), wat::parse_str(source)?)?;
    let guest = super::HostedGuest::from_path(file.path(), None)?;
    let policy = policy_fixture::context_policy("", "i32.const 0", "i32.const 0");
    assert!(matches!(guest.with_policy(policy), Err(error) if error.to_string().contains("policy config")));
    Ok(())
}
