use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use futures_executor::block_on;
use trogonai_harness_auth::{CatalogAccess, CatalogAuthority};
use trogonai_harness_contracts::provider::{Delivery, RequestOptions, ToolChoice};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedFailure, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::chat::Message;

use super::*;
use crate::retry::AGENT_STREAM_STALL_TIMEOUT;
use trogonai_harness_contracts::failure::PermissionDenied;
use trogonai_harness_contracts::permission::DenialReason;
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::service_tier::PremiumLatencyCapability;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolImage, ToolName, ToolStatus};

/// A transport that answers with a canned response and keeps what it was asked.
#[derive(Clone)]
struct Scripted {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
    failure: Option<fn() -> HttpError>,
    seen: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Scripted {
    fn answering(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: BTreeMap::new(),
            body: body.into(),
            failure: None,
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn failing(failure: fn() -> HttpError) -> Self {
        Self {
            status: 0,
            headers: BTreeMap::new(),
            body: String::new(),
            failure: Some(failure),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name.to_owned(), value.to_owned());
        self
    }

    /// The single request the provider made.
    fn only_request(&self) -> HttpRequest {
        let seen = self.seen.lock().expect("no panicking test");
        assert_eq!(seen.len(), 1, "expected exactly one request");
        seen[0].clone()
    }

    fn request_count(&self) -> usize {
        self.seen.lock().expect("no panicking test").len()
    }
}

#[async_trait]
impl HttpTransport for Scripted {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.seen.lock().expect("no panicking test").push(request);
        if let Some(failure) = self.failure {
            return Err(failure());
        }
        let chunks = self
            .body
            .as_bytes()
            .chunks(7)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect::<Vec<_>>();
        Ok(HttpResponse {
            status: self.status,
            headers: self.headers.clone(),
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

fn credential() -> Credential {
    Credential::new("sk-test-secret").expect("a credential")
}

/// A seam that has not resolved a credential yet.
#[derive(Debug, Clone, Default)]
struct NoCredential;

impl CredentialSeam for NoCredential {
    fn credential(&self) -> Option<Credential> {
        None
    }
}

#[derive(Debug, Clone, Default)]
struct HostManagedCredential;

impl CredentialSeam for HostManagedCredential {
    fn credential(&self) -> Option<Credential> {
        None
    }

    fn authorization(&self) -> Option<GatewayAuthorization> {
        Some(GatewayAuthorization::HostManaged)
    }
}

const A_CATALOG: &str = r#"{"data":[{"id":"openai/gpt-5","type":"language","tags":["tool-use"]}]}"#;

fn catalog_request(access: CatalogAccess<'_>) -> CatalogRequest<'_> {
    CatalogRequest {
        access,
        endpoint: "/coding-agent/v1/models",
        view: CatalogView::Full,
    }
}

fn no_tenant() -> CreditsRequest<'static> {
    CreditsRequest {
        credential: None,
        tenant: None,
    }
}

fn a_turn() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("anthropic/claude-opus-4").expect("a model"),
        messages: vec![Message::User {
            content: "hola".to_owned(),
            images: Vec::new(),
        }],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::VerifiedImages::none(),
    }
}

/// Runs a stream to completion and returns every event it produced.
fn drain(stream: EventStream) -> Vec<Result<StreamEvent, ProviderError>> {
    block_on(stream.collect::<Vec<_>>())
}

const ONE_TURN: &str = concat!(
    "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"hola\"}\n\n",
    "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    "data: [DONE]\n\n",
);

#[test]
fn hosted_gateway_title_model_matches_provider_policy() {
    assert_eq!(TITLE_MODEL, "openai/gpt-5.6-luna");
}

#[test]
fn a_turn_is_posted_with_everything_the_gateway_needs_to_route_it() {
    let transport = Scripted::answering(200, ONE_TURN);
    let provider = GatewayProvider::new(transport.clone(), credential())
        .billed_to("rust-fixture-team")
        .with_session_affinity("session_abc");

    drop(block_on(provider.stream(a_turn())).expect("a stream"));

    let request = transport.only_request();
    assert_eq!(request.url, "https://ai-gateway.vercel.sh/v4/ai/language-model");
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test-secret")
    );
    assert_eq!(
        request.headers.get("ai-language-model-id").map(String::as_str),
        Some("anthropic/claude-opus-4")
    );
    assert_eq!(
        request.headers.get("ai-language-model-streaming").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        request
            .headers
            .get("ai-language-model-specification-version")
            .map(String::as_str),
        Some("4")
    );
    assert_eq!(request.headers.get("HTTP-Referer").map(String::as_str), Some(REFERER));
    assert_eq!(
        request.headers.get(TEAM_HEADER).map(String::as_str),
        Some("rust-fixture-team")
    );
    assert_eq!(
        request.headers.get("x-session-affinity").map(String::as_str),
        Some("session_abc")
    );
    let body = request.body.expect("a body");
    assert!(str::from_utf8(&body).expect("utf8").contains("\"hola\""));
}

#[test]
fn a_host_managed_turn_reaches_the_transport_without_guest_authorization_bytes() {
    let transport = Scripted::answering(200, ONE_TURN);
    let provider = GatewayProvider::new(transport.clone(), HostManagedCredential);

    drop(block_on(provider.stream(a_turn())).expect("a stream"));

    let request = transport.only_request();
    assert!(!request.headers.contains_key("authorization"));
    assert_eq!(request.redirects, trogonai_harness_host::Redirects::Returned);
    assert_eq!(request.headers.get("user-agent").map(String::as_str), Some(USER_AGENT));
}

#[test]
fn refused_host_admission_never_reaches_the_transport() {
    struct RefusingAdmission;

    impl ProviderAdmission for RefusingAdmission {
        fn admit(&self) -> Result<(), trogonai_harness_contracts::provider::ProviderAdmissionError> {
            Err(trogonai_harness_contracts::provider::ProviderAdmissionError::Refused(
                "lease expired".to_owned(),
            ))
        }
    }

    let transport = Scripted::answering(200, ONE_TURN);
    let provider = GatewayProvider::new(transport.clone(), credential());

    let error = match block_on(provider.stream_admitted(a_turn(), &RefusingAdmission)) {
        Ok(_) => panic!("expired host authority must refuse the turn"),
        Err(error) => error,
    };

    assert!(matches!(error, ProviderError::Unauthorized(message) if message == "lease expired"));
    assert_eq!(transport.request_count(), 0);
}

#[test]
fn an_admitted_turn_sends_tool_images_after_the_acknowledgements_as_user_files() {
    struct Admitting;

    impl ProviderAdmission for Admitting {
        fn admit(&self) -> Result<(), trogonai_harness_contracts::provider::ProviderAdmissionError> {
            Ok(())
        }
    }

    fn image(data: &str) -> ToolImage {
        ToolImage {
            data: data.to_owned(),
            mime_type: "image/png".to_owned(),
        }
    }

    fn result(id: &str, content: String, status: ToolStatus, images: Vec<ToolImage>) -> Message {
        Message::ToolResult {
            tool_call_id: ToolCallId::new(id).expect("an id"),
            tool_name: ToolName::new("capture").expect("a name"),
            content,
            status,
            memory: Some(ToolResultMemory::inline(1, 1, false).carrying(images)),
            created_at: None,
        }
    }

    let large = "A".repeat(3 * 1024 * 1024);
    let denied = PermissionDenied::new(ToolName::new("capture").expect("a name"), DenialReason::UserDenied).to_json();
    let calls = ["first", "second", "denied"]
        .into_iter()
        .map(|id| {
            ToolCall::local(
                ToolCallId::new(id).expect("an id"),
                ToolName::new("capture").expect("a name"),
                "{}".to_owned(),
            )
        })
        .collect();
    let mut turn = a_turn();
    turn.messages.extend([
        Message::assistant(None, calls),
        result(
            "first",
            "screen".to_owned(),
            ToolStatus::Success,
            vec![image(&large), image("c2Vjb25k")],
        ),
        result("second", String::new(), ToolStatus::Success, vec![image(&large)]),
        result("denied", denied, ToolStatus::Error, vec![image("ZGVuaWVk")]),
    ]);
    let transport = Scripted::answering(200, ONE_TURN);
    let provider = GatewayProvider::new(transport.clone(), credential());

    drop(block_on(provider.stream_admitted(turn, &Admitting)).expect("a stream"));

    let body = transport.only_request().body.expect("a body");
    let body: serde_json::Value = serde_json::from_slice(&body).expect("json");
    let prompt = body["prompt"].as_array().expect("a prompt");
    assert_eq!(prompt.len(), 4);
    assert_eq!(prompt[2]["role"], "tool");
    let acknowledgements = prompt[2]["content"].as_array().expect("results");
    assert_eq!(acknowledgements.len(), 3);
    for acknowledgement in &acknowledgements[..2] {
        let values = acknowledgement["output"]["value"].as_array().expect("content");
        assert_eq!(acknowledgement["output"]["type"], "content");
        assert_eq!(values.len(), 1);
        assert_eq!(values[0]["type"], "text");
    }
    assert_eq!(acknowledgements[2]["output"]["type"], "execution-denied");
    assert_eq!(prompt[3]["role"], "user");
    let files: Vec<&serde_json::Value> = prompt[3]["content"]
        .as_array()
        .expect("parts")
        .iter()
        .filter(|part| part["type"] == "file")
        .collect();
    let sent: Vec<&str> = files
        .iter()
        .map(|part| part["data"]["data"].as_str().expect("base64"))
        .collect();
    assert_eq!(sent, [large.as_str(), "c2Vjb25k", large.as_str()]);
    assert!(
        files
            .iter()
            .all(|part| part["mediaType"] == "image/png" && part["data"]["type"] == "data")
    );
}

#[test]
fn every_request_says_which_trogonai_is_asking() {
    let transport = Scripted::answering(200, ONE_TURN);
    let provider = GatewayProvider::new(transport.clone(), credential());

    drop(block_on(provider.stream(a_turn())).expect("a stream"));

    assert_eq!(
        transport.only_request().headers.get("user-agent").map(String::as_str),
        Some(USER_AGENT),
    );
    assert!(USER_AGENT.starts_with("trogonai/"));
}

#[test]
fn asking_which_models_exist_is_not_a_turn_and_is_not_attributed_as_one() {
    let transport = Scripted::answering(200, r#"{"data":[{"id":"anthropic/claude-opus-4"}]}"#);
    let provider = GatewayProvider::new(transport.clone(), credential()).billed_to("rust-fixture-team");

    block_on(provider.models()).expect("a catalog");

    let request = transport.only_request();
    assert_eq!(request.headers.get("user-agent").map(String::as_str), Some(USER_AGENT),);
    assert_eq!(
        request.headers.get(TEAM_HEADER).map(String::as_str),
        Some("rust-fixture-team"),
    );
    assert!(!request.headers.contains_key("HTTP-Referer"));
    assert!(!request.headers.contains_key("X-Title"));
    assert!(!request.headers.contains_key("ai-gateway-protocol-version"));
    assert!(!request.headers.contains_key("ai-language-model-specification-version"));
}

#[test]
fn a_turn_with_no_team_does_not_claim_one() {
    let transport = Scripted::answering(200, ONE_TURN);
    let provider = GatewayProvider::new(transport.clone(), credential());

    drop(block_on(provider.stream(a_turn())).expect("a stream"));

    let request = transport.only_request();
    assert!(!request.headers.contains_key(TEAM_HEADER));
    assert!(!request.headers.contains_key("x-session-id"));
}

#[test]
fn a_streamed_turn_arrives_as_events_and_ends_with_its_completion() {
    let provider = GatewayProvider::new(Scripted::answering(200, ONE_TURN), credential());
    let stream = block_on(provider.stream(a_turn())).expect("a stream");

    let events = drain(stream)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .expect("a well-formed stream");

    assert_eq!(events.len(), 2);
    assert_eq!(events[0], StreamEvent::Content("hola".to_owned()));
    let StreamEvent::Finished(completion) = &events[1] else {
        panic!("the turn should have settled");
    };
    assert_eq!(completion.content.as_deref(), Some("hola"));
}

#[test]
fn a_refused_key_is_reported_as_a_refusal_and_not_a_failure() {
    let provider = GatewayProvider::new(
        Scripted::answering(401, r#"{"error":{"message":"invalid api key"}}"#),
        credential(),
    );

    match block_on(provider.stream(a_turn())) {
        Err(ProviderError::Unauthorized(message)) => {
            assert!(message.contains("invalid api key"), "{message}");
        }
        _ => panic!("a rejected key is not retryable"),
    }
}

#[test]
fn a_rate_limit_carries_the_wait_the_gateway_asked_for() {
    let provider = GatewayProvider::new(
        Scripted::answering(429, "slow down").with_header("retry-after", "30"),
        credential(),
    );

    assert!(matches!(
        block_on(provider.stream(a_turn())),
        Err(ProviderError::RateLimited {
            retry_after: Some(wait),
        }) if wait == Duration::from_secs(30)
    ));
}

#[test]
fn a_provider_that_broke_on_its_side_keeps_its_status() {
    let provider = GatewayProvider::new(Scripted::answering(503, "upstream unavailable"), credential());

    match block_on(provider.stream(a_turn())) {
        Err(ProviderError::Upstream { status, message }) => {
            assert_eq!(status, 503);
            assert!(message.contains("upstream unavailable"), "{message}");
        }
        _ => panic!("a provider outage is an upstream failure"),
    }
}

#[test]
fn a_bad_request_that_records_a_provider_413_is_a_request_too_large() {
    let refusal = r#"{"error":{"message":"Bad Request"},"providerMetadata":{"gateway":{"routing":{"modelAttempts":[{"providerAttempts":[{"provider":"anthropic","error":"Payload Too Large","statusCode":413},{"provider":"bedrock","error":"Input is too long.","statusCode":400}]}]}}}}"#;
    let provider = GatewayProvider::new(Scripted::answering(400, refusal), credential());

    match block_on(provider.stream(a_turn())) {
        Err(ProviderError::Upstream { status, .. }) => assert_eq!(status, 413),
        _ => panic!("a provider size rejection behind a fallback is too large"),
    }
}

#[test]
fn a_bad_request_whose_providers_never_answered_413_stays_a_bad_request() {
    let refusal = r#"{"error":{"message":"Input is too long."},"providerMetadata":{"gateway":{"routing":{"modelAttempts":[{"providerAttempts":[{"provider":"bedrock","statusCode":400}]}]}}}}"#;
    let provider = GatewayProvider::new(Scripted::answering(400, refusal), credential());

    assert!(matches!(
        block_on(provider.stream(a_turn())),
        Err(ProviderError::BadRequest(_))
    ));
}

#[test]
fn a_refusal_wrapped_in_a_page_too_long_to_read_is_still_a_refusal() {
    let page = format!("<html>{}</html>", "x".repeat(MAX_ERROR_BODY_BYTES + 4096));
    let provider = GatewayProvider::new(Scripted::answering(429, page), credential());

    assert!(matches!(
        block_on(provider.stream(a_turn())),
        Err(ProviderError::RateLimited { .. })
    ));
}

const QUOTED_KEY: &str = "gw-key-0123456789";

const MASKED_KEY: &str = "*****************";

const REFUSALS_QUOTING_THE_KEY: [&str; 3] = [
    "rejected gw-key-0123456789",
    r#"{"error":{"message":"bad credential gw-key-0123456789"}}"#,
    r#"{"error":{"message":"bad credential \u0067w-key-0123456789"}}"#,
];

fn quoted_key() -> Credential {
    Credential::new(QUOTED_KEY).expect("a credential")
}

fn refused_turn(seam: impl CredentialSeam + 'static, body: &str) -> String {
    let provider = GatewayProvider::new(Scripted::answering(403, body), seam);
    match block_on(provider.stream(a_turn())) {
        Err(ProviderError::Unauthorized(message)) => message,
        Err(other) => panic!("a 403 is a refusal, got {other:?}"),
        Ok(_) => panic!("a 403 is a refusal, got a stream"),
    }
}

fn refused_catalog(seam: impl CredentialSeam + 'static, body: &str) -> String {
    let provider = GatewayProvider::new(Scripted::answering(403, body), seam);
    match block_on(provider.model_catalog()) {
        Err(ProviderError::Unauthorized(message)) => message,
        other => panic!("a 403 is a refusal, got {other:?}"),
    }
}

#[test]
fn a_turn_refusal_never_repeats_the_key_it_was_sent_with() {
    for body in REFUSALS_QUOTING_THE_KEY {
        let message = refused_turn(quoted_key(), body);
        assert!(!message.contains(QUOTED_KEY), "{message}");
        assert!(message.contains(MASKED_KEY), "{message}");
        assert!(message.contains("bad credential") || message.contains("rejected"));
    }
}

#[test]
fn a_catalog_refusal_never_repeats_the_key_it_was_sent_with() {
    for body in REFUSALS_QUOTING_THE_KEY {
        let message = refused_catalog(quoted_key(), body);
        assert!(!message.contains(QUOTED_KEY), "{message}");
        assert!(message.contains(MASKED_KEY), "{message}");
        assert!(message.contains("bad credential") || message.contains("rejected"));
    }
}

#[test]
fn a_host_managed_refusal_keeps_the_body_the_host_will_mask_itself() {
    let body = r#"{"error":{"message":"bad credential gw-key-0123456789"}}"#;

    assert!(refused_turn(HostManagedCredential, body).contains(QUOTED_KEY));
    assert!(refused_catalog(HostManagedCredential, body).contains(QUOTED_KEY));
}

#[test]
fn a_masked_refusal_keeps_the_status_the_retry_policy_reads() {
    let page = format!("<html>{QUOTED_KEY}{}</html>", "x".repeat(MAX_ERROR_BODY_BYTES));
    let provider = GatewayProvider::new(Scripted::answering(429, page), quoted_key());
    assert!(matches!(
        block_on(provider.stream(a_turn())),
        Err(ProviderError::RateLimited { .. })
    ));

    let provider = GatewayProvider::new(
        Scripted::answering(400, "malformed request from gw-key-0123456789"),
        quoted_key(),
    );
    match block_on(provider.stream(a_turn())) {
        Err(ProviderError::BadRequest(message)) => {
            assert!(!message.contains(QUOTED_KEY), "{message}");
        }
        _ => panic!("a 400 is a bad request"),
    }

    let provider = GatewayProvider::new(
        Scripted::answering(502, "upstream rejected gw-key-0123456789"),
        quoted_key(),
    );
    match block_on(provider.model_catalog()) {
        Err(ProviderError::Upstream { status, message }) => {
            assert_eq!(status, 502);
            assert!(!message.contains(QUOTED_KEY), "{message}");
        }
        other => panic!("a 502 is an upstream failure, got {other:?}"),
    }
}

#[test]
fn a_request_that_never_left_the_machine_is_safe_to_send_again() {
    let provider = GatewayProvider::new(
        Scripted::failing(|| HttpError::Transport {
            message: "connection refused".to_owned(),
            possibly_delivered: false,
        }),
        credential(),
    );

    match block_on(provider.stream(a_turn())) {
        Err(ProviderError::Transport { failure, .. }) => {
            assert_eq!(failure.delivery, Delivery::DefinitelyUnsent);
            assert!(failure.is_retry_safe());
        }
        _ => panic!("a refused connection is a transport failure"),
    }
}

#[test]
fn a_request_that_may_already_have_been_billed_is_not_resent_blindly() {
    let provider = GatewayProvider::new(Scripted::failing(|| HttpError::Timeout), credential());

    match block_on(provider.stream(a_turn())) {
        Err(ProviderError::Transport { failure, .. }) => {
            assert_eq!(failure.delivery, Delivery::PossiblySent);
            assert!(!failure.is_retry_safe());
        }
        _ => panic!("a timeout is a transport failure"),
    }
}

#[test]
fn a_credits_lookup_names_the_team_where_this_endpoint_reads_it() {
    let transport = Scripted::answering(200, r#"{"balance":"10"}"#);
    let provider = GatewayProvider::new(transport.clone(), credential()).billed_to("rust-fixture-team");
    let tenant = TeamId::parse("rust-fixture-team").expect("a team");

    block_on(provider.look_up(&CreditsRequest {
        credential: Some(&credential()),
        tenant: Some(&tenant),
    }));

    let request = transport.only_request();
    assert_eq!(
        request.url,
        "https://ai-gateway.vercel.sh/coding-agent/v1/credits?teamId=rust-fixture-team"
    );
    assert!(
        !request.headers.contains_key(TEAM_HEADER),
        "the credits endpoint ignores the team header"
    );
}

#[test]
fn a_credits_lookup_for_a_key_that_carries_its_own_team_names_none() {
    let transport = Scripted::answering(200, r#"{"balance":"10"}"#);
    let provider = GatewayProvider::new(transport.clone(), credential());

    block_on(provider.look_up(&CreditsRequest {
        credential: Some(&credential()),
        tenant: None,
    }));

    assert_eq!(
        transport.only_request().url,
        "https://ai-gateway.vercel.sh/coding-agent/v1/credits"
    );
}

#[test]
fn credits_the_gateway_named_are_reported_as_it_wrote_them() {
    let report = block_on(
        GatewayProvider::new(
            Scripted::answering(200, r#"{"balance":"10","used":"2","plan":"pro"}"#),
            credential(),
        )
        .look_up(&no_tenant()),
    );

    assert_eq!(
        report,
        CreditsReport::Reported {
            balance: Some("10".to_owned()),
            used: Some("2".to_owned()),
            plan: Some("pro".to_owned()),
            raw_json: None,
        }
    );
}

#[test]
fn an_account_answer_trogonai_no_longer_recognises_is_shown_rather_than_called_empty() {
    let body = r#"{"remaining":"10"}"#;
    let report = block_on(GatewayProvider::new(Scripted::answering(200, body), credential()).look_up(&no_tenant()));

    assert_eq!(
        report,
        CreditsReport::Reported {
            balance: None,
            used: None,
            plan: None,
            raw_json: Some(body.to_owned()),
        }
    );
    assert_eq!(report.snapshot().render_text(), format!("[credits] {body}\n"));
}

#[test]
fn an_account_answer_that_is_not_a_document_says_so_rather_than_reporting_zero() {
    let report =
        block_on(GatewayProvider::new(Scripted::answering(200, "not json"), credential()).look_up(&no_tenant()));

    assert_eq!(report, CreditsReport::failed(CREDITS_UNREADABLE));
}

#[test]
fn an_account_answer_of_the_wrong_shape_is_told_apart_from_one_that_is_not_json() {
    let report = block_on(GatewayProvider::new(Scripted::answering(200, "[]"), credential()).look_up(&no_tenant()));

    assert_eq!(report, CreditsReport::failed(CREDITS_UNEXPECTED));
}

#[test]
fn a_gateway_that_refused_the_credits_question_explains_itself() {
    let report = block_on(
        GatewayProvider::new(
            Scripted::answering(401, r#"{"error":{"message":"invalid api key"}}"#),
            credential(),
        )
        .look_up(&no_tenant()),
    );

    match report {
        CreditsReport::Failed(message) => {
            assert!(message.contains("invalid api key"), "{message}");
        }
        _ => panic!("a refusal is not an account report"),
    }
}

#[test]
fn a_gateway_that_could_not_be_reached_about_credits_says_that_and_not_why() {
    let report =
        block_on(GatewayProvider::new(Scripted::failing(|| HttpError::Timeout), credential()).look_up(&no_tenant()));

    assert_eq!(report, CreditsReport::failed(CREDITS_UNREACHABLE));
}

#[test]
fn a_key_is_checked_with_itself_and_not_with_whatever_trogonai_is_already_using() {
    let transport = Scripted::answering(200, A_CATALOG);
    let check = GatewayKeyCheck::new(transport.clone(), GatewayEndpoint::production());
    let pasted = Credential::new("sk-pasted-key").expect("a credential");

    assert_eq!(block_on(check.validate(&pasted)), ApiKeyVerdict::Accepted);

    let request = transport.only_request();
    assert_eq!(request.url, "https://ai-gateway.vercel.sh/coding-agent/v1/models");
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-pasted-key")
    );
}

#[test]
fn a_key_the_gateway_would_not_take_is_refused_and_nothing_else_is() {
    for status in [401, 403] {
        let check = GatewayKeyCheck::new(Scripted::answering(status, ""), GatewayEndpoint::production());
        assert_eq!(
            block_on(check.validate(&credential())),
            ApiKeyVerdict::Refused,
            "{status}"
        );
    }
    for status in [404, 429, 500, 503] {
        let check = GatewayKeyCheck::new(Scripted::answering(status, ""), GatewayEndpoint::production());
        assert_eq!(
            block_on(check.validate(&credential())),
            ApiKeyVerdict::Unavailable,
            "{status}"
        );
    }
}

#[test]
fn a_key_nobody_could_be_asked_about_is_not_treated_as_a_typo() {
    let check = GatewayKeyCheck::new(
        Scripted::failing(|| HttpError::Transport {
            message: "connection refused".to_owned(),
            possibly_delivered: false,
        }),
        GatewayEndpoint::production(),
    );

    assert_eq!(block_on(check.validate(&credential())), ApiKeyVerdict::Unavailable);
}

#[test]
fn a_catalog_lists_only_the_models_that_answer_prompts() {
    let transport = Scripted::answering(
        200,
        concat!(
            r#"{"data":[{"type":"language","id":"anthropic/claude-opus-4"},"#,
            r#"{"type":"embedding","id":"openai/text-embedding-3"},"#,
            r#"{"type":"language"},"#,
            r#"{"id":"untyped/model"}]}"#,
        ),
    );
    let provider = GatewayProvider::new(transport.clone(), credential());

    let models = block_on(provider.models()).expect("a catalog");

    assert_eq!(
        models.iter().map(ModelId::as_str).collect::<Vec<_>>(),
        ["anthropic/claude-opus-4", "untyped/model"]
    );
    assert_eq!(transport.only_request().url, "https://ai-gateway.vercel.sh/v1/models");
}

#[test]
fn the_full_catalog_says_which_efforts_and_speeds_each_model_offers() {
    let transport = Scripted::answering(
        200,
        concat!(
            r#"{"data":[{"type":"language","id":"openai/gpt-5","tags":["reasoning"],"#,
            r#""reasoning_options":[{"type":"effort","values":["low","high"]}],"#,
            r#""fast_options":[{"type":"toggle"}]},"#,
            r#"{"type":"embedding","id":"openai/text-embedding-3"},"#,
            r#"{"type":"language","id":"vendor/plain"}]}"#,
        ),
    );
    let provider = GatewayProvider::new(transport.clone(), credential());

    let catalog = block_on(provider.model_catalog()).expect("a catalog");

    let reasoning = catalog
        .iter()
        .find(|entry| entry.id.as_str() == "openai/gpt-5")
        .expect("the reasoning model");
    assert_eq!(
        reasoning
            .reasoning_efforts
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["low", "high"]
    );
    assert!(reasoning.supports_fast_mode);
    let plain = catalog
        .iter()
        .find(|entry| entry.id.as_str() == "vendor/plain")
        .expect("the plain model");
    assert!(plain.reasoning_efforts.is_empty());
    assert!(!plain.supports_fast_mode);
    assert_eq!(catalog.len(), 2, "only language models are described");
    assert_eq!(transport.only_request().url, "https://ai-gateway.vercel.sh/v1/models");
}

#[test]
fn a_full_catalog_trogonai_cannot_read_is_not_guessed_at() {
    let provider = GatewayProvider::new(Scripted::answering(200, r#"{"models":[]}"#), credential());

    assert!(matches!(
        block_on(provider.model_catalog()),
        Err(ProviderError::Malformed(_))
    ));
}

#[test]
fn a_catalog_trogonai_cannot_read_is_not_guessed_at() {
    let provider = GatewayProvider::new(Scripted::answering(200, r#"{"models":[]}"#), credential());

    assert!(matches!(block_on(provider.models()), Err(ProviderError::Malformed(_))));
}

#[test]
fn a_local_gateway_is_asked_at_its_own_address() {
    let transport = Scripted::answering(200, ONE_TURN);
    let provider = GatewayProvider::new(transport.clone(), credential())
        .at(GatewayEndpoint::resolve(Some("http://127.0.0.1:43123")));

    drop(block_on(provider.stream(a_turn())).expect("a stream"));

    assert_eq!(
        transport.only_request().url,
        "http://127.0.0.1:43123/v4/ai/language-model"
    );
}

#[test]
fn a_login_names_its_team_where_the_token_cannot_and_a_key_names_it_where_it_can() {
    let credential = credential();

    let login = Scripted::answering(200, A_CATALOG);
    let provider = GatewayProvider::new(login.clone(), credential.clone());
    let access = trogonai_harness_auth::catalog_access_for_credential(
        Some(CredentialSource::TrogonaiLogin),
        &credential,
        Some("rust-fixture-team"),
    );
    block_on(provider.fetch(&catalog_request(access))).expect("a catalog");

    let request = login.only_request();
    assert_eq!(
        request.url,
        "https://ai-gateway.vercel.sh/coding-agent/v1/models?teamId=rust-fixture-team"
    );
    assert!(!request.headers.contains_key(TEAM_HEADER));

    let key = Scripted::answering(200, A_CATALOG);
    let provider = GatewayProvider::new(key.clone(), credential.clone());
    let access = trogonai_harness_auth::catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        Some("rust-fixture-team"),
    );
    block_on(provider.fetch(&catalog_request(access))).expect("a catalog");

    let request = key.only_request();
    assert_eq!(request.url, "https://ai-gateway.vercel.sh/coding-agent/v1/models");
    assert_eq!(
        request.headers.get(TEAM_HEADER).map(String::as_str),
        Some("rust-fixture-team")
    );
}

#[test]
fn a_team_that_could_not_sit_in_a_url_unescaped_is_not_sent_at_all() {
    let credential = credential();
    let transport = Scripted::answering(200, A_CATALOG);
    let provider = GatewayProvider::new(transport.clone(), credential.clone());

    block_on(provider.fetch(&catalog_request(CatalogAccess::Authenticated {
        source: CredentialSource::TrogonaiLogin,
        credential: &credential,
        team_context: Some("team 123&admin=1"),
        account_id: None,
        authority: CatalogAuthority::Automatic,
    })))
    .expect("a catalog");

    assert_eq!(
        transport.only_request().url,
        "https://ai-gateway.vercel.sh/coding-agent/v1/models"
    );
}

fn catalog_padded_to(bytes: usize) -> String {
    let mut body = String::from(A_CATALOG);
    body.push_str(&" ".repeat(bytes - body.len()));
    body
}

fn public_catalog_request() -> CatalogRequest<'static> {
    catalog_request(CatalogAccess::PublicOnly(
        trogonai_harness_auth::CatalogPublicOnly::NoCredential,
    ))
}

#[test]
fn a_catalog_up_to_sixteen_mebibytes_is_read_whole() {
    let body = catalog_padded_to(12 * 1024 * 1024);
    let provider = GatewayProvider::new(Scripted::answering(200, body), credential());

    let entries = block_on(provider.fetch(&public_catalog_request())).expect("a catalog");

    assert_eq!(entries.len(), 1);
}

#[test]
fn a_catalog_over_sixteen_mebibytes_is_malformed_rather_than_silently_cut() {
    let body = catalog_padded_to(16 * 1024 * 1024 + 1);
    let provider = GatewayProvider::new(Scripted::answering(200, body), credential());

    let failure = block_on(provider.fetch(&public_catalog_request())).expect_err("too large");

    assert_eq!(failure.category, FailureCategory::MalformedResponse);
}

#[test]
fn a_full_catalog_over_sixteen_mebibytes_is_malformed() {
    let body = catalog_padded_to(16 * 1024 * 1024 + 1);
    let provider = GatewayProvider::new(Scripted::answering(200, body), credential());

    let error = block_on(provider.model_catalog()).expect_err("too large");

    assert!(matches!(error, ProviderError::Malformed(_)), "{error:?}");
}

#[test]
fn asking_for_the_public_catalog_sends_nothing_that_could_identify_anyone() {
    let transport = Scripted::answering(200, A_CATALOG);
    let provider = GatewayProvider::new(transport.clone(), credential());

    block_on(provider.fetch(&catalog_request(CatalogAccess::PublicOnly(
        trogonai_harness_auth::CatalogPublicOnly::NoCredential,
    ))))
    .expect("a catalog");

    let request = transport.only_request();
    assert!(
        !request.headers.contains_key("authorization"),
        "the provider's own credential is not a licence to send one"
    );
    assert!(!request.headers.contains_key(TEAM_HEADER));
    assert_eq!(
        request.headers.get("user-agent").map(String::as_str),
        Some(USER_AGENT),
        "trogonai-agent still says who is asking"
    );
    assert!(!request.headers.contains_key("HTTP-Referer"));
    assert!(!request.headers.contains_key("X-Title"));
}

#[test]
fn a_refused_catalog_carries_the_status_the_retry_policy_reads() {
    let credential = credential();
    let provider = GatewayProvider::new(Scripted::answering(401, "no"), credential.clone());
    let access = trogonai_harness_auth::catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        None,
    );

    let failure = block_on(provider.fetch(&catalog_request(access))).expect_err("a refusal");
    assert_eq!(failure.category, FailureCategory::Authentication);
    assert_eq!(failure.http_status, Some(HttpStatus::new(401)));
    assert!(failure.allows_public_fallback());
}

#[test]
fn a_catalog_request_that_never_arrived_may_be_asked_for_again() {
    let credential = credential();
    let provider = GatewayProvider::new(
        Scripted::failing(|| HttpError::Transport {
            message: "connection reset".to_owned(),
            possibly_delivered: false,
        }),
        credential.clone(),
    );
    let access = trogonai_harness_auth::catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        None,
    );

    let failure = block_on(provider.fetch(&catalog_request(access))).expect_err("a failure");
    assert_eq!(failure.category, FailureCategory::Transport);
    assert_eq!(failure.http_status, None);
    assert!(failure.retryable);
}

#[test]
fn a_catalog_the_caller_walked_away_from_is_not_a_gateway_failure() {
    let credential = credential();
    let provider = GatewayProvider::new(Scripted::failing(|| HttpError::Cancelled), credential.clone());
    let access = trogonai_harness_auth::catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        None,
    );

    let failure = block_on(provider.fetch(&catalog_request(access))).expect_err("a failure");
    assert_eq!(failure.category, FailureCategory::Cancellation);
    assert!(!failure.retryable);
    assert!(
        !failure.allows_public_fallback(),
        "changing your mind is not a reason to ask again without the credential"
    );
}

#[test]
fn a_catalog_body_trogonai_cannot_read_is_not_guessed_at() {
    let credential = credential();
    let provider = GatewayProvider::new(Scripted::answering(200, r#"{"models":[]}"#), credential.clone());
    let access = trogonai_harness_auth::catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        None,
    );

    let failure = block_on(provider.fetch(&catalog_request(access))).expect_err("a failure");
    assert_eq!(failure.category, FailureCategory::MalformedResponse);
}

#[test]
fn a_provider_holding_a_ceiling_remembers_only_that_much_of_the_turn() {
    let provider = GatewayProvider::new(Scripted::answering(200, ONE_TURN), credential()).capturing_at_most(2);

    let events = drain(block_on(provider.stream(a_turn())).expect("a turn the gateway served"));

    let Some(Ok(StreamEvent::Finished(completion))) = events.last() else {
        panic!("a stream ends with its completion, got {events:?}");
    };
    assert_eq!(completion.content.as_deref(), Some("ho"));
}

#[test]
fn production_stream_completion_reports_only_valid_reasoning_breakdowns() {
    let cases = [
        (r#"{"total":25,"reasoning":5}"#, Some(5)),
        (r#"{"total":25}"#, None),
        (r#"{"total":25,"reasoning":"5"}"#, None),
        (r#"{"total":25,"reasoning":5.5}"#, None),
        (r#"{"total":25,"reasoning":-1}"#, None),
        (r#"{"total":25,"reasoning":26}"#, None),
    ];

    for (output, reasoning_tokens) in cases {
        let body = format!(
            "data: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"stop\"}},\
                 \"usage\":{{\"inputTokens\":{{\"total\":10}},\"outputTokens\":{output}}}}}\n\n"
        );
        let provider = GatewayProvider::new(Scripted::answering(200, body), credential());
        let events = drain(block_on(provider.stream(a_turn())).expect("a turn the gateway served"));
        let Some(Ok(StreamEvent::Finished(completion))) = events.last() else {
            panic!("a stream ends with its completion, got {events:?}");
        };
        assert_eq!(completion.usage.input_tokens, Some(10));
        assert_eq!(completion.usage.output_tokens, Some(25));
        assert_eq!(completion.usage.reasoning_tokens, reasoning_tokens);
    }
}

/// A transport that answers a scripted sequence and counts what it was asked.
#[derive(Clone)]
struct Sequenced {
    answers: Arc<Mutex<VecDeque<Answer>>>,
    asked: Arc<Mutex<usize>>,
}

/// One answer in a scripted sequence.
#[derive(Clone, Copy)]
enum Answer {
    Failing(fn() -> HttpError),
    Answering(u16),
}

impl Sequenced {
    fn of(answers: Vec<Answer>) -> Self {
        Self {
            answers: Arc::new(Mutex::new(answers.into())),
            asked: Arc::new(Mutex::new(0)),
        }
    }

    fn asked(&self) -> usize {
        *self.asked.lock().expect("no panicking test")
    }
}

#[async_trait]
impl HttpTransport for Sequenced {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        *self.asked.lock().expect("no panicking test") += 1;
        let answer = self
            .answers
            .lock()
            .expect("no panicking test")
            .pop_front()
            .expect("the transport was asked more often than the test scripted");
        match answer {
            Answer::Failing(failure) => Err(failure()),
            Answer::Answering(status) => Ok(HttpResponse {
                status,
                headers: BTreeMap::new(),
                body: Box::pin(futures_util::stream::empty::<Result<Bytes, HttpError>>()),
            }),
        }
    }
}

/// A failure that proves the request never left.
fn unsent() -> HttpError {
    HttpError::Transport {
        message: "no route to host".to_owned(),
        possibly_delivered: false,
    }
}

/// A failure that proves nothing about whether the request left.
fn maybe_sent() -> HttpError {
    HttpError::Transport {
        message: "connection reset by peer".to_owned(),
        possibly_delivered: true,
    }
}

/// A transport that withdraws the request after its first send.
#[derive(Clone)]
struct CancelAfterFirst {
    cancel: CancelToken,
    asked: Arc<Mutex<usize>>,
}

#[async_trait]
impl HttpTransport for CancelAfterFirst {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        *self.asked.lock().expect("no panicking test") += 1;
        self.cancel.cancel();
        Err(unsent())
    }
}

/// A ladder of `limit` attempts whose only clock is the one it moves.
fn ladder(limit: usize) -> (FixedClock, Attempts) {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let attempts = Attempts::new(
        NonZeroUsize::new(limit).expect("a limit of at least one attempt"),
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(timer) as Arc<dyn Timer>,
    );
    (clock, attempts)
}

#[test]
fn a_connection_that_never_carried_the_request_is_opened_again() {
    let transport = Sequenced::of(vec![
        Answer::Failing(unsent),
        Answer::Failing(unsent),
        Answer::Answering(200),
    ]);
    let (clock, attempts) = ladder(3);
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts);

    let _carried = block_on(provider.stream(a_turn())).expect("a turn the third attempt carried");

    assert_eq!(transport.asked(), 3);
    assert_eq!(clock.elapsed(), Duration::from_millis(150 + 300));
}

#[test]
fn the_shared_script_proves_a_safe_retry_and_the_successful_stream_are_both_consumed() {
    let transport = Arc::new(
        ScriptedTransport::new()
            .refusing(unsent())
            .answering(ScriptedReply::new(200).chunks(ONE_TURN.as_bytes().chunks(7).map(Bytes::copy_from_slice))),
    );
    let (clock, attempts) = ladder(3);
    let provider = GatewayProvider::new(Arc::clone(&transport), credential()).retrying(attempts);
    let events = drain(block_on(provider.stream(a_turn())).unwrap())
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(events[0], StreamEvent::Content("hola".into()));
    assert!(matches!(events.last(), Some(StreamEvent::Finished(_))));
    assert_eq!(transport.served_failures(), vec![ScriptedFailure::Request(unsent())]);
    assert_eq!(transport.sent().len(), 2);
    assert_eq!(clock.elapsed(), Duration::from_millis(150));
    transport.assert_consumed();
}

#[test]
fn the_shared_script_proves_a_disconnected_stream_is_not_billed_twice() {
    let transport = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200).disconnected()));
    let (_, attempts) = ladder(3);
    let provider = GatewayProvider::new(Arc::clone(&transport), credential()).retrying(attempts);
    let events = drain(block_on(provider.stream(a_turn())).unwrap());
    assert!(matches!(events.as_slice(), [Err(ProviderError::Transport { .. })]));
    assert!(matches!(
        transport.served_failures().as_slice(),
        [ScriptedFailure::Body(HttpError::Transport {
            possibly_delivered: true,
            ..
        })]
    ));
    assert_eq!(transport.sent().len(), 1);
    transport.assert_consumed();
}

#[test]
fn the_shared_script_proves_a_pending_stream_hits_the_host_deadline() {
    assert_pending_stream_deadline(GatewayRetryPolicy::DEFAULT, AGENT_STREAM_STALL_TIMEOUT);
}

#[test]
fn a_custom_stream_stall_timeout_is_honored() {
    let timeout = Duration::from_secs(1);
    assert_pending_stream_deadline(GatewayRetryPolicy::DEFAULT.with_stream_stall_timeout(timeout), timeout);
}

fn assert_pending_stream_deadline(policy: GatewayRetryPolicy, timeout: Duration) {
    let transport = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200).pending_body()));
    let (clock, attempts) = ladder(3);
    let provider = GatewayProvider::new(Arc::clone(&transport), credential()).retrying(attempts.under(policy));
    let events = drain(block_on(provider.stream(a_turn())).unwrap());
    assert!(matches!(
        events.as_slice(),
        [Err(ProviderError::Transport { failure, .. })] if failure.cause == NetworkFailureCause::StreamStalled
    ));
    assert_eq!(transport.served_failures(), vec![ScriptedFailure::PendingBody]);
    assert_eq!(clock.elapsed(), timeout);
    assert_eq!(transport.sent().len(), 1);
    transport.assert_consumed();
}

#[test]
fn a_request_that_may_already_have_been_served_is_never_sent_twice() {
    let transport = Sequenced::of(vec![Answer::Failing(maybe_sent)]);
    let (_clock, attempts) = ladder(3);
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts);

    let refused = block_on(provider.stream(a_turn()))
        .err()
        .expect("a request that may have been served");

    assert!(matches!(refused, ProviderError::Transport { .. }));
    assert_eq!(transport.asked(), 1);
}

#[test]
fn a_status_the_gateway_says_to_wait_on_is_asked_again() {
    let transport = Sequenced::of(vec![Answer::Answering(503), Answer::Answering(200)]);
    let (clock, attempts) = ladder(3);
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts);

    let _answered = block_on(provider.stream(a_turn())).expect("a turn the second attempt was answered");

    assert_eq!(transport.asked(), 2);
    assert_eq!(clock.elapsed(), Duration::from_millis(150));
}

#[test]
fn a_refusal_the_request_itself_earned_is_not_asked_again() {
    let transport = Sequenced::of(vec![Answer::Answering(400)]);
    let (_clock, attempts) = ladder(3);
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts);

    let refused = block_on(provider.stream(a_turn()))
        .err()
        .expect("a request the gateway would not take");

    assert!(matches!(refused, ProviderError::BadRequest(_)));
    assert_eq!(transport.asked(), 1);
}

#[test]
fn a_caller_who_asked_to_stop_is_never_billed_for_one_more_attempt() {
    let transport = Sequenced::of(Vec::new());
    let (_clock, attempts) = ladder(3);
    let cancel = CancelToken::new();
    cancel.cancel();
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts.stopped_by(cancel));

    let stopped = block_on(provider.stream(a_turn()))
        .err()
        .expect("a caller who had already stopped");

    assert!(matches!(stopped, ProviderError::Cancelled));
    assert_eq!(transport.asked(), 0);
}

#[test]
fn a_ladder_that_ran_out_of_time_reports_that_rather_than_the_answer() {
    let transport = Sequenced::of(vec![Answer::Answering(200)]);
    let (_clock, attempts) = ladder(3);
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts.within(Duration::ZERO));

    let refused = block_on(provider.stream(a_turn()))
        .err()
        .expect("a ladder with no time to climb");

    assert!(matches!(refused, ProviderError::Transport { ref message, .. } if message.contains("in time")));
    assert_eq!(transport.asked(), 1);
}

#[test]
fn a_policy_cannot_loosen_a_stricter_attempt_limit_or_deadline() {
    let (_clock, attempts) = ladder(2);
    let attempts = attempts.within(Duration::from_secs(1)).under(
        GatewayRetryPolicy::DEFAULT
            .with_attempt_limit(NonZeroUsize::new(5).expect("a limit of at least one attempt"))
            .with_setup_timeout(Duration::from_secs(10)),
    );

    assert_eq!(attempts.policy.attempt_limit(), 2);
    assert_eq!(attempts.policy.setup_timeout(), Duration::from_secs(1));
}

#[test]
fn a_stricter_policy_caps_provider_advice_and_the_number_of_sends() {
    let (clock, attempts) = ladder(4);
    let policy = GatewayRetryPolicy::DEFAULT
        .with_attempt_limit(NonZeroUsize::new(2).expect("two sends"))
        .with_setup_timeout(Duration::from_secs(4))
        .with_base_delay(Duration::ZERO)
        .with_retry_after_max(Duration::from_secs(1));
    let attempts = attempts.under(policy);
    assert_eq!(attempts.policy, policy);
    assert!(format!("{attempts:?}").contains("GatewayRetryPolicy"));
    assert_eq!(attempts.policy.base_delay(), Duration::ZERO);
    let transport = Scripted::answering(503, "busy").with_header("Retry-After", "30");
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts);
    assert!(block_on(provider.stream(a_turn())).is_err());
    assert_eq!(clock.elapsed(), policy.retry_after_max());
    assert_eq!(transport.request_count(), 2);
}

#[test]
fn a_zero_backoff_retries_an_unsent_request_immediately() {
    let (clock, attempts) = ladder(2);
    let transport = Sequenced::of(vec![Answer::Failing(unsent), Answer::Answering(200)]);
    let provider = GatewayProvider::new(transport.clone(), credential())
        .retrying(attempts.under(GatewayRetryPolicy::DEFAULT.with_base_delay(Duration::ZERO)));
    let _stream = block_on(provider.stream(a_turn())).expect("the retry succeeded");
    assert_eq!(clock.elapsed(), Duration::ZERO);
    assert_eq!(transport.asked(), 2);
}

struct RetryTask(AtomicBool);

impl Wake for RetryTask {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn a_finished_retry_releases_its_task_before_the_provider_is_cancelled() {
    let (_, attempts) = ladder(2);
    let cancel = CancelToken::new();
    let transport = Sequenced::of(vec![Answer::Failing(unsent), Answer::Answering(200)]);
    let provider = GatewayProvider::new(transport, credential()).retrying(attempts.stopped_by(cancel.clone()));
    let task = Arc::new(RetryTask(AtomicBool::new(false)));
    {
        let waker = Waker::from(Arc::clone(&task));
        let mut context = Context::from_waker(&waker);
        let mut request = provider.stream(a_turn());
        assert!(request.as_mut().poll(&mut context).is_pending());
        assert!(matches!(request.as_mut().poll(&mut context), Poll::Ready(Ok(_))));
    }
    assert_eq!(Arc::strong_count(&task), 1, "the retry still holds its task waker");
    task.0.store(false, Ordering::Relaxed);
    cancel.cancel();
    assert!(!task.0.load(Ordering::Relaxed), "cancellation woke a completed retry");
}

#[test]
fn cancellation_preempts_both_an_immediate_and_an_in_progress_retry_wait() {
    let (clock, attempts) = ladder(2);
    let deadline = Duration::from_secs(10);
    block_on(async {
        let wait = wait_for_retry(&attempts, deadline, Duration::from_secs(1));
        pin_mut!(wait);
        assert!(futures_util::poll!(&mut wait).is_pending());
        attempts.cancel.cancel();
        assert!(matches!(wait.await, Err(HttpError::Cancelled)));
    });
    let elapsed = clock.elapsed();
    assert!(matches!(
        block_on(wait_for_retry(&attempts, deadline, Duration::ZERO)),
        Err(HttpError::Cancelled)
    ));
    assert_eq!(clock.elapsed(), elapsed);
}

#[test]
fn a_very_large_retry_wait_is_cut_to_the_remaining_setup_budget() {
    let transport = Sequenced::of(vec![Answer::Failing(unsent), Answer::Failing(unsent)]);
    let (clock, attempts) = ladder(3);
    let attempts = attempts
        .within(Duration::from_secs(1))
        .under(GatewayRetryPolicy::DEFAULT.with_base_delay(Duration::from_secs(60)));
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts);

    let refused = block_on(provider.stream(a_turn()))
        .err()
        .expect("a wait longer than the setup budget");

    assert!(matches!(refused, ProviderError::Transport { ref message, .. } if message.contains("in time")));
    assert_eq!(clock.elapsed(), Duration::from_secs(1));
    assert_eq!(transport.asked(), 1);
}

#[test]
fn a_very_long_retry_wait_is_cancellable() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let attempts = Attempts::new(
        NonZeroUsize::new(2).expect("a limit of at least one attempt"),
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(timer) as Arc<dyn Timer>,
    )
    .under(GatewayRetryPolicy::DEFAULT.with_base_delay(Duration::from_secs(60)))
    .stopped_by(cancel.clone());
    let transport = CancelAfterFirst {
        cancel,
        asked: Arc::new(Mutex::new(0)),
    };
    let provider = GatewayProvider::new(transport.clone(), credential()).retrying(attempts);

    let stopped = block_on(provider.stream(a_turn()))
        .err()
        .expect("a caller who withdrew during the wait");

    assert!(matches!(stopped, ProviderError::Cancelled));
    assert_eq!(clock.elapsed(), Duration::ZERO);
    assert_eq!(*transport.asked.lock().expect("no panicking test"), 1);
}

#[test]
fn a_turn_asked_of_a_credential_seam_that_has_not_resolved_one_yet_is_refused() {
    let transport = Scripted::answering(200, ONE_TURN);
    let provider = GatewayProvider::new(transport.clone(), NoCredential);

    match block_on(provider.stream(a_turn())) {
        Err(ProviderError::Unauthorized(_)) => {}
        Err(other) => panic!("expected a missing-credential refusal, got {other:?}"),
        Ok(_) => panic!("no credential should refuse rather than ask"),
    }
    assert!(
        transport.seen.lock().expect("no panicking test").is_empty(),
        "a request with no credential should never reach the transport"
    );
}

#[test]
fn a_catalog_of_models_asked_of_a_credential_seam_that_has_not_resolved_one_yet_is_refused() {
    let transport = Scripted::answering(200, r#"{"data":[]}"#);
    let provider = GatewayProvider::new(transport.clone(), NoCredential);

    match block_on(provider.models()) {
        Err(ProviderError::Unauthorized(_)) => {}
        other => panic!("no credential should refuse rather than ask, got {other:?}"),
    }
    assert!(
        transport.seen.lock().expect("no panicking test").is_empty(),
        "a request with no credential should never reach the transport"
    );
}

#[test]
fn a_provider_handed_no_ladder_asks_once_and_reports_what_it_got() {
    let transport = Sequenced::of(vec![Answer::Failing(unsent)]);
    let provider = GatewayProvider::new(transport.clone(), credential());

    let refused = block_on(provider.stream(a_turn()))
        .err()
        .expect("a request that never left");

    assert!(matches!(refused, ProviderError::Transport { .. }));
    assert_eq!(transport.asked(), 1);
}
#[test]
fn premium_host_capability_uses_live_catalog_and_never_delivers_a_turn() {
    for (body, expected) in [
        (
            r#"{"data":[{"id":"openai/gpt-6-astra","owned_by":"openai","pricing":{"service_tiers":{"ultrafast":{"input":1,"output":1}}}}]}"#,
            PremiumLatencyCapability::Ultrafast,
        ),
        (
            r#"{"data":[{"id":"openai/gpt-6-astra","owned_by":"openai"}]}"#,
            PremiumLatencyCapability::Unsupported,
        ),
        (
            r#"{"data":[{"id":"openai/gpt-6-astra","owned_by":"openai","pricing":{"service_tiers":{"ultrafast":{"input":1}}}}]}"#,
            PremiumLatencyCapability::Unsupported,
        ),
        (r#"{"data":[]}"#, PremiumLatencyCapability::Unknown),
    ] {
        let transport = Scripted::answering(200, body);
        let provider = GatewayProvider::new(transport.clone(), credential());
        let provider: &dyn StreamProvider = &provider;
        assert_eq!(
            block_on(provider.premium_latency_capability(
                &ModelId::new("openai/gpt-6-astra").unwrap(),
                &trogonai_harness_types::ProviderRouting::gateway_default(),
            ))
            .unwrap(),
            expected,
        );
        assert_eq!(transport.request_count(), 1);
        assert_eq!(
            transport.only_request().method,
            trogonai_harness_host::http::Method::Get
        );
    }
}

#[test]
fn premium_host_capability_denies_ineligible_models_and_strict_routes_without_http() {
    let transport = Scripted::answering(200, "{}");
    let provider = GatewayProvider::new(transport.clone(), credential());
    for (model, routing) in [
        (
            "anthropic/model",
            trogonai_harness_types::ProviderRouting::gateway_default(),
        ),
        (
            "openai/gpt-6-astra",
            trogonai_harness_types::ProviderRouting::new(
                trogonai_harness_types::ProviderOrder::from_slugs(["azure"]).unwrap(),
                true,
            ),
        ),
    ] {
        assert_eq!(
            block_on(provider.premium_latency_capability(&ModelId::new(model).unwrap(), &routing)).unwrap(),
            PremiumLatencyCapability::Unsupported,
        );
    }
    assert_eq!(transport.request_count(), 0);
}

#[test]
fn subscription_routes_deny_premium_host_capability_without_http() {
    let transport = Scripted::answering(200, "{}");
    let codex = crate::openai_codex::CodexStreamProvider::new(
        transport.clone(),
        credential(),
        CredentialSource::ChatgptSubscription,
    );
    let grok =
        crate::xai_grok::GrokStreamProvider::new(transport.clone(), credential(), CredentialSource::GrokSubscription);
    for provider in [&codex as &dyn StreamProvider, &grok] {
        assert_eq!(
            block_on(provider.premium_latency_capability(
                &ModelId::new("openai/gpt-6-astra").unwrap(),
                &trogonai_harness_types::ProviderRouting::gateway_default(),
            ))
            .unwrap(),
            PremiumLatencyCapability::Unsupported,
        );
    }
    assert_eq!(transport.request_count(), 0);
}

#[test]
fn premium_host_capability_propagates_unreadable_catalogs() {
    let provider = GatewayProvider::new(Scripted::answering(200, "{}"), credential());
    assert!(matches!(
        block_on(provider.premium_latency_capability(
            &ModelId::new("openai/gpt-6-astra").unwrap(),
            &trogonai_harness_types::ProviderRouting::gateway_default(),
        )),
        Err(ProviderError::Malformed(_))
    ));
}

#[test]
fn unsupported_ultrafast_models_are_rejected_without_http_delivery() {
    let transport = Scripted::answering(200, "{}");
    let provider = GatewayProvider::new(transport.clone(), credential());
    let mut turn = a_turn();
    turn.options.provider.service_tier = trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast;
    assert!(matches!(
        block_on(provider.stream(turn)),
        Err(ProviderError::BadRequest(_))
    ));
    assert_eq!(transport.request_count(), 0);
}

#[test]
fn an_unverified_catalog_prevents_ultrafast_model_delivery() {
    let transport = Scripted::answering(200, r#"{"data":[]}"#);
    let provider = GatewayProvider::new(transport.clone(), credential());
    let mut turn = a_turn();
    turn.model = ModelId::new("openai/gpt-6-astra").unwrap();
    turn.options.provider.service_tier = trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast;
    assert!(matches!(
        block_on(provider.stream(turn)),
        Err(ProviderError::BadRequest(_))
    ));
    assert_eq!(transport.request_count(), 1);
    assert_eq!(
        transport.only_request().method,
        trogonai_harness_host::http::Method::Get
    );
}

#[test]
fn a_verified_catalog_opts_in_without_claiming_served_confirmation() {
    let transport = Scripted::answering(
        200,
        r#"{"data":[{"id":"openai/gpt-6-astra","owned_by":"openai","pricing":{"service_tiers":{"ultrafast":{"input":1,"output":1}}}}]}"#,
    );
    let provider = GatewayProvider::new(transport.clone(), credential());
    let mut turn = a_turn();
    turn.model = ModelId::new("openai/gpt-6-astra").unwrap();
    turn.options.provider.service_tier = trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast;
    turn.options.provider.fast = true;
    drop(block_on(provider.stream(turn)).unwrap());
    let requests = transport.seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let body: serde_json::Value = serde_json::from_slice(requests[1].body.as_ref().unwrap()).unwrap();
    assert_eq!(
        body["providerOptions"]["gateway"]["only"],
        serde_json::json!(["openai"])
    );
    assert_eq!(body["providerOptions"]["openai"]["serviceTier"], "ultrafast");
    assert!(body["providerOptions"]["gateway"].get("speed").is_none());
}
#[test]
fn a_strict_non_openai_route_is_rejected_before_catalog_or_model_delivery() {
    let transport = Scripted::answering(200, "{}");
    let provider = GatewayProvider::new(transport.clone(), credential());
    let mut turn = a_turn();
    turn.model = ModelId::new("openai/gpt-6-astra").unwrap();
    turn.options.provider.service_tier = trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast;
    turn.options.provider.routing = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["azure"]).unwrap(),
        true,
    );
    assert!(matches!(
        block_on(provider.stream(turn)),
        Err(ProviderError::BadRequest(_))
    ));
    assert_eq!(transport.request_count(), 0);
}
