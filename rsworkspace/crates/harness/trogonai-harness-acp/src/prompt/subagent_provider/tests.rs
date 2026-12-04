use futures_executor::block_on;
use trogonai_harness_subagent::SubagentProvider;
use trogonai_harness_subagent::outcome::OutcomeReport;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ToolCallId, ToolLifecycleId, ToolName, TurnId};

use crate::prompt::subagent_test_support::{bound_provider_state, inspect_command, subagent_call};

use super::*;

fn sample_status() -> SubagentStatus {
    SubagentStatus {
        session_title: Some("child".into()),
        model: "openai/gpt-5".into(),
        effort: ReasoningEffort::Auto,
        input_tokens: 4_000,
        context_window: Some(100_000),
    }
}

fn refused_code(outcome: &Outcome) -> Option<&str> {
    match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    }
}

#[test]
fn an_unbound_provider_refuses_with_host_unavailable() {
    let provider = AcpSubagentProvider::new();
    let outcome = block_on(provider.execute(
        &inspect_command("missing-child"),
        &ToolCallId::new("q-call").expect("a tool call id"),
        None,
    ));

    assert_eq!(refused_code(&outcome), Some("host_unavailable"));
}

#[test]
fn installing_a_host_bundle_succeeds_when_the_store_is_open() {
    let (_ctx, host, _provider) = bound_provider_state();
    assert!(host.is_some(), "a host bundle was installed");
}

#[test]
fn bind_invocation_starts_with_no_completion() {
    let (_turn, _host, provider) = bound_provider_state();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    provider.bind_invocation(&subagent_call(), lifecycle_id);
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn clear_turn_unbinds_the_host() {
    let (ctx, _host, provider) = bound_provider_state();
    provider.clear_turn();
    let outcome = block_on(provider.execute(
        &inspect_command("missing-child"),
        &ToolCallId::new("z-call").expect("a tool call id"),
        None,
    ));
    assert_eq!(refused_code(&outcome), Some("host_unavailable"));
    drop(ctx);
}

#[test]
fn clear_invocation_resets_completion_state() {
    let (_turn, _host, provider) = bound_provider_state();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    provider.bind_invocation(&subagent_call(), lifecycle_id);
    provider.clear_invocation(&call_id);
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn bound_host_inspect_reaches_the_child_store() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &inspect_command("00000000-0000-4000-8000-000000000002"),
        &ToolCallId::new("call-3").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn clear_turn_clears_a_pending_invocation_binding() {
    let (_turn, _host, provider) = bound_provider_state();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    provider.bind_invocation(&subagent_call(), lifecycle_id);
    provider.clear_turn();
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn bind_invocation_replaces_the_prior_call_binding() {
    let (_turn, _host, provider) = bound_provider_state();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    provider.bind_invocation(&subagent_call(), lifecycle_id.clone());
    let other_id = ToolCallId::new("z-call").expect("a tool call id");
    let other_call = ToolCall::local(
        other_id.clone(),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"action":"run","task":"lint the crate"}"#.into(),
    );
    provider.bind_invocation(&other_call, ToolLifecycleId::new(TurnId::new(1), other_id.clone()));
    assert!(provider.take_completion(&call_id).is_none());
    assert!(provider.take_completion(&other_id).is_none());
}

#[test]
fn rebinding_turn_keeps_the_host_available() {
    let (ctx, host, provider) = bound_provider_state();
    let host = host.expect("a host bundle was installed");
    provider.bind_turn(&ctx, &host);
    let bundle = &*host;
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &inspect_command("00000000-0000-4000-8000-000000000099"),
        &ToolCallId::new("call-5").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn take_completion_is_empty_until_progress_publishes_a_status() {
    let (_turn, _host, provider) = bound_provider_state();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    provider.bind_invocation(&subagent_call(), lifecycle_id);
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn bind_turn_twice_keeps_the_same_provider_slot() {
    let (ctx, host, provider) = bound_provider_state();
    let host = host.expect("a host bundle was installed");
    provider.bind_turn(&ctx, &host);
    provider.bind_turn(&ctx, &host);
    provider.clear_turn();
    let outcome = block_on(provider.execute(
        &inspect_command("missing-child"),
        &ToolCallId::new("call-after-double-bind").expect("a tool call id"),
        None,
    ));
    assert_eq!(refused_code(&outcome), Some("host_unavailable"));
}

#[test]
fn two_concurrently_bound_calls_keep_separate_completion_status() {
    let (ctx, _host, provider) = bound_provider_state();
    let fast_id = ToolCallId::new("call-fast").expect("a tool call id");
    let slow_id = ToolCallId::new("call-slow").expect("a tool call id");
    let fast_call = ToolCall::local(
        fast_id.clone(),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"action":"run","task":"fast review"}"#.into(),
    );
    let slow_call = ToolCall::local(
        slow_id.clone(),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"action":"run","task":"slow review"}"#.into(),
    );
    provider.bind_invocation(&fast_call, ToolLifecycleId::new(TurnId::new(1), fast_id.clone()));
    provider.bind_invocation(&slow_call, ToolLifecycleId::new(TurnId::new(1), slow_id.clone()));

    provider.invocations.note_completion(&fast_id, sample_status());
    assert_eq!(provider.take_completion(&fast_id).as_ref(), Some(&sample_status()));
    assert!(
        provider.take_completion(&slow_id).is_none(),
        "the slow sibling's completion is untouched by the fast sibling's"
    );

    provider.clear_invocation(&fast_id);
    assert!(
        provider.invocations.progress_sink(&ctx, &slow_id).is_some(),
        "clearing the fast call must not clear the slow sibling"
    );
    provider.clear_invocation(&slow_id);
}
