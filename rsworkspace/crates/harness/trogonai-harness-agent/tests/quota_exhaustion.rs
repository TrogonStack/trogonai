//! Gateway refusals retain actionable recovery semantics at the agent boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures_executor::block_on;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use trogonai_harness_agent::attempt_loop::HttpRefusal;
use trogonai_harness_agent::gateway_step::{AttemptFailureError, GatewayStep, Watching, stream_gateway_completion};
use trogonai_harness_agent::{Agent, AgentError};
use trogonai_harness_contracts::{AllowAll, ToolContext};
use trogonai_harness_contracts::{ProviderRequest, VerifiedImages};
use trogonai_harness_gateway::GatewayProvider;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{Credential, HttpStatus, Message, ModelId};
use trogonai_harness_types::{SessionId, ToolCallId};

fn refusal(status: u16, body: &str) -> HttpRefusal {
    let transport = Arc::new(
        ScriptedTransport::new().answering(
            ScriptedReply::new(status)
                .header("retry-after", "7")
                .body(body.as_bytes()),
        ),
    );
    let provider = GatewayProvider::new(transport.clone(), Credential::new("quota-fixture-secret").unwrap());
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let failure = block_on(stream_gateway_completion(
        &provider,
        ProviderRequest {
            model: ModelId::new("rust/fixture1").unwrap(),
            messages: vec![Message::user("hello")],
            tools: vec![],
            selected_dynamic: vec![],
            tool_choice: Default::default(),
            options: Default::default(),
            images: VerifiedImages::none(),
        },
        GatewayStep {
            clock: &clock,
            model: "rust/fixture1",
            origin: trogonai_harness_gateway::CallOrigin::default(),
            cancel: &cancel,
            interrupt: None,
            purpose: trogonai_harness_gateway::ModelPurpose::Agent,
            observation: None,
            network: None,
            attempt: std::num::NonZeroU32::MIN,
            telemetry: None,
        },
        &mut Watching(|_| {}),
    ))
    .expect_err("scripted refusal");
    assert_eq!(transport.sent().len(), 1);
    let AttemptFailureError::Provider { metric, .. } = &failure else {
        panic!("provider refusal")
    };
    assert_eq!(
        metric.status(),
        Some(HttpStatus::new(if status == 403 { 401 } else { status }))
    );
    if matches!(
        &failure,
        AttemptFailureError::Provider {
            error: trogonai_harness_contracts::ProviderError::QuotaExhausted,
            ..
        }
    ) {
        assert_eq!(metric.failure().unwrap().text(), "quota_exhausted");
        assert!(
            !trogonai_harness_agent::provider_stream_failure::is_retryable_model_failure(
                trogonai_harness_agent::network_record::failure_kind_from_provider_error(
                    &trogonai_harness_contracts::ProviderError::QuotaExhausted
                )
            )
        );
    }
    let refusal = HttpRefusal::of(&failure).expect("HTTP refusal");
    assert!(!refusal.diagnostic().as_str().contains("quota-fixture-secret"));
    refusal
}

#[test]
fn structured_quota_exhaustion_is_terminal_at_the_public_agent_boundary() {
    let result = refusal(
        429,
        r#"{"error":{"code":"insufficient_quota","message":"quota-fixture-secret"}}"#,
    );
    assert_eq!(result.status(), HttpStatus::new(429));
    assert!(
        !result.worth_asking_again(),
        "exhausted quota must not admit a futile resend"
    );
    assert!(
        result.diagnostic().as_str().contains("quota"),
        "quota needs an actionable diagnosis"
    );
}

#[test]
fn ordinary_missing_and_malformed_rate_limits_keep_retry_after() {
    for body in [
        r#"{"error":{"code":"rate_limit_exceeded"}}"#,
        "",
        "{",
        "insufficient_quota",
    ] {
        let result = refusal(429, body);
        assert!(result.worth_asking_again());
        assert_eq!(result.retry_after(), Some(Duration::from_secs(7)));
    }
}

#[test]
fn documented_spend_and_credit_caps_are_terminal() {
    for body in [
        r#"{"error":{"code":"credit_balance_exhausted","type":"insufficient_quota"}}"#,
        r#"{"error":{"code":"organization_spend_limit_exceeded"}}"#,
        r#"{"error":{"code":"project_spend_limit_exceeded"}}"#,
        r#"{"error":{"code":"api_key_spend_limit_exceeded"}}"#,
        r#"{"error":{"code":"organization_usage_limit_exceeded"}}"#,
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"spend limit reached","details":{"error_code":"enforced_spend_limit_reached"}}}"#,
    ] {
        let result = refusal(429, body);
        assert!(!result.worth_asking_again(), "{body}");
    }
}

#[test]
fn a_concurrency_limit_is_a_rate_limit_that_keeps_its_wait() {
    for body in [
        r#"{"error":{"message":"Concurrent requests limit exceeded for model 'some-model'","code":"rate_limit_exceeded"}}"#,
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"Number of concurrent connections has exceeded your rate limit."}}"#,
    ] {
        let result = refusal(429, body);
        assert!(result.worth_asking_again(), "{body}");
        assert_eq!(result.retry_after(), Some(Duration::from_secs(7)), "{body}");
    }
}

#[test]
fn forbidden_quota_text_does_not_become_a_retryable_quota_refusal() {
    let result = refusal(
        403,
        r#"{"error":{"code":"insufficient_quota","message":"quota-fixture-secret"}}"#,
    );
    assert!(!result.worth_asking_again());
    assert!(result.rejected_the_credential());
}

/// Runs one prompt against a gateway answering `reply`, and answers how the
/// run ended and how many requests it sent.
fn run_agent(reply: ScriptedReply) -> (Result<trogonai_harness_agent::TurnReport, AgentError>, usize) {
    let transport = Arc::new(ScriptedTransport::new().answering(reply));
    let provider = Arc::new(GatewayProvider::new(
        transport.clone(),
        Credential::new("quota-fixture-secret").unwrap(),
    ));
    let agent = Agent::new(
        provider,
        Rc::new(Dispatcher::new(Registry::new(), Arc::new(AllowAll))),
        ModelId::new("rust/fixture1").unwrap(),
    );
    let context = ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("quota-test").unwrap(),
        call_id: ToolCallId::new("pending").unwrap(),
        mode: trogonai_harness_contracts::PermissionMode::Yolo,
        workspace_roots: vec![],
        home: None,
        tool_result_store: None,
    };
    let result = block_on(agent.run(vec![Message::user("hello")], &context, |_| {}));
    (result, transport.sent().len())
}

fn assert_quota_refusal_without_resending(reply: ScriptedReply, shape: &str) {
    let (result, sent) = run_agent(reply);
    assert!(
        matches!(
            result,
            Err(AgentError::Provider(
                trogonai_harness_contracts::ProviderError::QuotaExhausted
            ))
        ),
        "{shape}: {result:?}"
    );
    assert_eq!(sent, 1, "{shape}");
}

/// The error objects a provider sends when no wait will clear the refusal.
const QUOTA_ERRORS: &[&str] = &[
    r#"{"code":"insufficient_quota"}"#,
    r#"{"type":"insufficient_quota","code":"credit_balance_exhausted"}"#,
    r#"{"code":"organization_spend_limit_exceeded"}"#,
    r#"{"type":"rate_limit_error","details":{"error_code":"enforced_spend_limit_reached"}}"#,
    r#"{"type":"rate_limit_error","details":{"error_code":"linked_organization_spend_limit_reached"}}"#,
];

#[test]
fn basic_agent_returns_quota_refusal_without_resending() {
    for error in QUOTA_ERRORS {
        let body = format!(r#"{{"type":"error","error":{error}}}"#);
        assert_quota_refusal_without_resending(ScriptedReply::new(429).body(body.as_bytes()), error);
    }
}

#[test]
fn a_quota_refusal_inside_an_open_stream_ends_the_turn_as_the_http_refusal_does() {
    for error in QUOTA_ERRORS {
        let wire = format!(
            "data: {{\"type\":\"error\",\"error\":{error}}}\n\ndata: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"error\"}}}}\n\n"
        );
        assert_quota_refusal_without_resending(ScriptedReply::new(200).body(wire.as_bytes()), error);
    }
}
