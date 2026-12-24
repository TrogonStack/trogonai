//! A configured provider is asked to describe a model its definition does
//! not, once, and the answer feeds everything that reads the model's limits.

#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_agent::configured_route::{
    ModelDescriptions, bundle, describe_selected_model, describe_served_models,
};
use trogonai_harness_config::Registry;
use trogonai_harness_gateway::ConfiguredStreamTiming;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::{ModelId, ProviderId};

struct PendingTimer;

#[async_trait::async_trait]
impl trogonai_harness_host::Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

const DESCRIPTION: &str = r#"{"id":"claude-next-1","max_input_tokens":300000,"max_tokens":20000,
    "capabilities":{"image_input":{"supported":true},
        "thinking":{"types":{"adaptive":{"supported":true}}},
        "effort":{"high":{"supported":true}}}}"#;

fn timing() -> ConfiguredStreamTiming {
    ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer))
}

fn anthropic() -> ProviderId {
    ProviderId::parse("anthropic").expect("a provider id")
}

fn model(id: &str) -> ModelId {
    ModelId::new(id).expect("a model id")
}

fn describe(
    registry: &mut Registry,
    descriptions: &ModelDescriptions,
    transport: &Arc<ScriptedTransport>,
    id: &str,
    key: Option<&str>,
) {
    futures_executor::block_on(describe_selected_model(
        registry,
        descriptions,
        anthropic(),
        &model(id),
        transport,
        &timing(),
        key,
        &CancelToken::new(),
    ));
}

#[test]
fn a_model_the_definition_does_not_describe_gets_its_limits_from_the_provider() {
    let transport = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(DESCRIPTION)));
    let mut registry = Registry::default();

    describe(
        &mut registry,
        &ModelDescriptions::new(),
        &transport,
        "claude-next-1",
        Some("key"),
    );

    let sent = transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://api.anthropic.com/v1/models/claude-next-1");
    assert_eq!(sent[0].headers.get("x-api-key").map(String::as_str), Some("key"));

    // The capability resolver and the wire encoder both read this bundle.
    let bundle = bundle(anthropic(), &registry).expect("the provider");
    let row = bundle.spec().model("claude-next-1").expect("the described model");
    assert_eq!(row.context_window, Some(300_000));
    assert_eq!(row.max_output_tokens, Some(20_000));
    let capabilities = bundle.lookup_capabilities("claude-next-1");
    assert_eq!(
        capabilities.context_window().map(std::num::NonZeroU32::get),
        Some(300_000)
    );
    assert!(capabilities.features().explicit_caching);
}

#[test]
fn a_described_model_and_a_provider_with_no_key_are_never_asked() {
    let transport = Arc::new(ScriptedTransport::new());
    let mut registry = Registry::default();
    let descriptions = ModelDescriptions::new();

    // Built in to the definition.
    describe(&mut registry, &descriptions, &transport, "claude-opus-5-5", Some("key"));
    // Unknown, but there is no key to ask with.
    describe(&mut registry, &descriptions, &transport, "claude-next-1", None);

    assert!(transport.sent().is_empty());
    assert!(
        bundle(anthropic(), &registry)
            .expect("the provider")
            .spec()
            .model("claude-next-1")
            .is_none()
    );
}

#[test]
fn a_provider_is_asked_about_a_model_once_whatever_it_answered() {
    let descriptions = ModelDescriptions::new();

    // An answer is remembered: a fresh registry is filled without asking again.
    let transport = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(DESCRIPTION)));
    describe(
        &mut Registry::default(),
        &descriptions,
        &transport,
        "claude-next-1",
        Some("key"),
    );
    let mut fresh = Registry::default();
    describe(&mut fresh, &descriptions, &transport, "claude-next-1", Some("key"));
    assert_eq!(transport.sent().len(), 1);
    assert!(
        bundle(anthropic(), &fresh)
            .expect("the provider")
            .spec()
            .model("claude-next-1")
            .is_some()
    );

    // So is a refusal: the model keeps its defaults and nobody is asked twice.
    let refusing = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(500)));
    let mut registry = Registry::default();
    describe(&mut registry, &descriptions, &refusing, "claude-other-1", Some("key"));
    describe(&mut registry, &descriptions, &refusing, "claude-other-1", Some("key"));
    assert_eq!(refusing.sent().len(), 1);
    assert!(
        bundle(anthropic(), &registry)
            .expect("the provider")
            .spec()
            .model("claude-other-1")
            .is_none()
    );
}

#[test]
fn a_provider_is_asked_for_its_list_once_and_every_listed_model_is_then_described() {
    let list = r#"{"data":[
        {"id":"claude-listed-1","max_input_tokens":400000,"max_tokens":30000},
        {"id":"claude-opus-5-5","max_input_tokens":1,"max_tokens":1}
    ],"has_more":false}"#;
    let transport = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(list)));
    let descriptions = ModelDescriptions::new();
    let mut registry = Registry::default();
    let ask = |registry: &mut Registry| {
        futures_executor::block_on(describe_served_models(
            registry,
            &descriptions,
            anthropic(),
            &transport,
            &timing(),
            Some("key"),
            &CancelToken::new(),
        ));
    };

    ask(&mut registry);
    // A second session on the same connection, or another registry copy.
    let mut fresh = Registry::default();
    ask(&mut fresh);

    let sent = transport.sent();
    assert_eq!(sent.len(), 1, "the list is fetched once");
    assert_eq!(sent[0].url, "https://api.anthropic.com/v1/models?limit=1000");
    for registry in [&registry, &fresh] {
        let bundle = bundle(anthropic(), registry).expect("the provider");
        assert_eq!(
            bundle
                .spec()
                .model("claude-listed-1")
                .expect("the listed model")
                .context_window,
            Some(400_000)
        );
        // The definition's own description is never replaced by the list's.
        assert_eq!(
            bundle
                .spec()
                .model("claude-opus-5-5")
                .expect("the built-in model")
                .context_window,
            Some(1_000_000)
        );
        let offered: Vec<String> = bundle
            .described_catalog()
            .into_iter()
            .map(|entry| entry.id.as_str().to_owned())
            .collect();
        assert!(offered.contains(&"claude-listed-1".to_owned()), "{offered:?}");
    }
}
