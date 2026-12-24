use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_agent::context_contract::{
    ContextProvider, GatheredContribution, ProviderContext, StaticContextInput, TransientContextInput,
    no_applicable_project_context,
};
use trogonai_harness_config::context_limits::Limits as ContextLimits;
use trogonai_harness_types::Message;

use super::*;

#[derive(Debug)]
struct FoundProject(&'static str);

#[async_trait]
impl ContextProvider for FoundProject {
    fn id(&self) -> &str {
        "found"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext {
            content: Some(self.0.to_owned()),
            ..ProviderContext::default()
        }
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

#[derive(Debug)]
struct SilentProject;

#[async_trait]
impl ContextProvider for SilentProject {
    fn id(&self) -> &str {
        "silent"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        no_applicable_project_context()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

fn initial_input<'a>(workspace_root: &'a Path, context_limits: &'a ContextLimits) -> InitialContextInput<'a> {
    InitialContextInput {
        turn: trogonai_harness_agent::context_contract::ContextTurnId::scoped("acp-test", 1),
        workspace_root,
        access_scope: None,
        targets: &[],
        omissions: &[],
        omission_summary: None,
        context_limits,
        bounded_reconstruction: false,
    }
}

#[test]
fn a_connection_with_gathering_off_is_not_asked_at_all() {
    let registry = Registry::new(Arc::new(FoundProject("# rules")));
    let limits = ContextLimits::default();
    let input = initial_input(Path::new("/workspace"), &limits);

    let refreshed = futures_executor::block_on(refresh_project_context(false, &registry, &input));

    assert_eq!("", refreshed.model_visible());
}

#[test]
fn a_connection_with_gathering_on_shows_what_the_provider_found() {
    let registry = Registry::new(Arc::new(FoundProject("# House rules\nuse tabs")));
    let limits = ContextLimits::default();
    let input = initial_input(Path::new("/workspace"), &limits);

    let refreshed = futures_executor::block_on(refresh_project_context(true, &registry, &input));

    assert_eq!("# House rules\nuse tabs", refreshed.model_visible());
}

#[test]
fn a_gather_that_found_nothing_shows_the_model_nothing() {
    let registry = Registry::new(Arc::new(SilentProject));
    let limits = ContextLimits::default();
    let input = initial_input(Path::new("/workspace"), &limits);

    let refreshed = futures_executor::block_on(refresh_project_context(true, &registry, &input));

    assert_eq!("", refreshed.model_visible());
}

fn found(content: &str) -> GatheredContextSnapshot {
    GatheredContextSnapshot {
        contribution: Some(GatheredContribution {
            provider_id: "project_rules".to_owned(),
            content: content.to_owned(),
        }),
        ..GatheredContextSnapshot::default()
    }
}

#[test]
fn what_the_gather_found_is_what_the_model_is_shown() {
    let context = TurnProjectContext::shown(found("# House rules\nuse tabs"));

    assert_eq!("# House rules\nuse tabs", context.model_visible());
}

#[test]
fn a_turn_that_gathered_nothing_shows_the_model_nothing() {
    let context = TurnProjectContext::shown(GatheredContextSnapshot::default());

    assert_eq!("", context.model_visible());
}

#[test]
fn a_connection_that_does_not_gather_shows_the_model_nothing() {
    let context = TurnProjectContext::withheld();

    assert_eq!("", context.model_visible());
}
