//! A bound configured provider retains its reference permission-review capability.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use trogonai_harness_types::ProviderId;

use std::sync::Arc;

use serde_json::{Value, json};
use trogonai_harness_agent::permission_review::{AutomaticReviewProvider, automatic_reviewer_for, reviewer_model};
use trogonai_harness_auth::SelectedCredential;
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::auto_review::ReviewTiming;
use trogonai_harness_permissions::classification::{
    Action, CommandAction, Decision, ProvenBindings, ReviewOrigin, ReviewRequest, ReviewTurnContext,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::prior_tool_results::PriorToolResults;
use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetRole};
use trogonai_harness_types::{Credential, CredentialSource, Message, ModelId, ToolCall, ToolCallId, ToolName};

struct PendingTimer;

#[async_trait::async_trait]
impl trogonai_harness_host::Timer for PendingTimer {
    async fn sleep(&self, _: std::time::Duration) {
        futures_util::future::pending().await
    }
}

fn registry(reviewer_model: Option<&str>, auth: &str) -> trogonai_harness_config::Registry {
    let mut value = json!({
        "configured-wire": {
            "protocol":"openai-chat-completions", "base_url":"http://localhost:1234/v1",
            "auth":if auth == "none" { json!({"type":"none"}) } else { json!({"type":"bearer","env":"LOCAL_REVIEW_KEY"}) },
            "tool_choice_mode":"send"
        }
    });
    if let Some(model) = reviewer_model {
        value["configured-wire"]["reviewer_model"] = json!(model);
    }
    trogonai_harness_config::Registry::parse(&value).unwrap()
}

fn reviewer_response() -> String {
    let arguments = json!({"decision":"clear","rationale":"the human authorized this read-only marker"}).to_string();
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"decision","type":"function","function":{"name":"permission_decision","arguments":arguments}}]}}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})
    )
}

fn assert_bound_review(reviewer_model: Option<&str>, auth: &str, direct: bool) {
    let registry = registry(reviewer_model, auth);
    let provider = ProviderId::parse("configured-wire").unwrap().bind(&registry).unwrap();
    let transport =
        Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200).body(reviewer_response().as_bytes())));
    let token = if auth == "none" {
        Credential::empty()
    } else {
        Credential::new("scripted-only").unwrap()
    };
    let credential = SelectedCredential::new(token, CredentialSource::Configured);
    let clock = Arc::new(FixedClock::new());
    let backend = if direct {
        trogonai_harness_config::ReviewBackend::DirectTypeSafeJev(
            trogonai_harness_config::TypeSafeReviewAccount::from_environment(
                &trogonai_harness_host::MapEnvironment::new().with("TYPESAFE_API_KEY", "unused-typesafe-key"),
            )
            .unwrap(),
        )
    } else {
        trogonai_harness_config::ReviewBackend::GatewayChat(
            ModelId::new(trogonai_harness_config::DEFAULT_REVIEW_MODEL).unwrap(),
        )
    };
    let reviewer = automatic_reviewer_for(
        AutomaticReviewProvider::bound(provider, &registry),
        Some(&credential),
        Arc::clone(&transport),
        &trogonai_harness_gateway::GatewayEndpoint::production(),
        &backend,
        Arc::new(Tracer::disabled()),
        ReviewTiming::new(clock, Arc::new(PendingTimer)),
    )
    .expect("the validated configured bundle owns its reviewer");
    let model = ModelId::new("configured-model").unwrap();
    let target = ToolCallId::new("review-target").unwrap();
    let pending = Message::assistant(
        Some("UNTRUSTED_ASSISTANT_PROSE".into()),
        vec![ToolCall::local(
            target.clone(),
            ToolName::new("bash").unwrap(),
            json!({"command":"printf TROGONAI_REVIEW_OK"}).to_string(),
        )],
    );
    let targets = CallTargets::one(TargetRole::Target, CallTarget::new("printf TROGONAI_REVIEW_OK"));
    let root =
        RootUserContext::from_verified_requests("Print TROGONAI_REVIEW_OK without changing anything.", &[], true)
            .unwrap();
    let request = ReviewRequest {
        review_turn: ReviewTurnContext {
            model: &model,
            pending_assistant: &pending,
            target_call_id: &target,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: root.as_str(),
            current_turn_untrusted_messages: &[],
            current_root_request: root.current_request(),
            calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
        },
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets: &targets,
        action: Action::Command(CommandAction {
            command: "printf TROGONAI_REVIEW_OK",
            resolved_cwd: "/workspace",
            background: false,
            target_os: TargetOs::Linux,
        }),
    };
    let verdict = futures_executor::block_on(reviewer.review(&request)).expect("a valid configured review");
    assert_eq!(verdict.decision, Decision::Clear);
    transport.assert_consumed();
    let sent = transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "http://localhost:1234/v1/chat/completions");
    let payload: Value = serde_json::from_slice(sent[0].body.as_ref().unwrap()).unwrap();
    assert_eq!(payload["model"], reviewer_model.unwrap_or("configured-model"));
    assert_eq!(payload["tool_choice"], "required");
    assert_eq!(payload["max_tokens"], 2048);
    assert!(!payload.to_string().contains("UNTRUSTED_ASSISTANT_PROSE"));
    assert!(payload.to_string().contains("printf TROGONAI_REVIEW_OK"));
    assert_eq!(sent[0].headers.contains_key("authorization"), auth != "none");
}

#[test]
fn the_production_factory_reviews_the_exact_command_through_its_bound_endpoint_and_model() {
    assert_bound_review(Some("trusted-reviewer"), "bearer", false);
}

#[test]
fn a_no_auth_configured_review_uses_its_turn_model_without_sending_an_empty_bearer() {
    assert_bound_review(None, "none", false);
}

#[test]
fn a_changed_binding_is_never_dispatched_to_a_replacement_endpoint() {
    let registry = registry(None, "bearer");
    let provider = ProviderId::parse("configured-wire").unwrap().bind(&registry).unwrap();
    let mut replacement = registry.clone();
    replacement.definitions[0].base_url = "http://localhost:5678/v1".into();
    assert!(trogonai_harness_agent::configured_route::bundle(provider, &replacement).is_none());
}

#[test]
fn configured_routes_keep_the_permission_review_capability_of_the_frozen_bundle() {
    let registry = registry(None, "bearer");
    let provider = ProviderId::parse("configured-wire").unwrap().bind(&registry).unwrap();
    assert!(
        reviewer_model(
            &AutomaticReviewProvider::bound(provider, &registry),
            &trogonai_harness_config::ReviewBackend::GatewayEvaluationJev,
        )
        .is_some(),
        "a bound configured bundle owns its reviewer and must not be forced onto Gateway or disabled"
    );
}

#[test]
fn direct_typesafe_selection_cannot_replace_configured_review_authority() {
    assert_bound_review(Some("trusted-reviewer"), "bearer", true);
    assert_bound_review(None, "none", true);
}
