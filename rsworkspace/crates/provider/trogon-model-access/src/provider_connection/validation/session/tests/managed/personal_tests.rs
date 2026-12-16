use super::super::Config as StreamConfig;
use super::*;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message as _;
use oauth::{OAuthRelay, PersonalOAuth, PersonalProtocol, PersonalRoute};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_connector_relay::{RelayFetchResponse, RelayTransport, SignedRelayRequest};
use trogonai_proto::connections::{
    connections::{
        state::v1alpha1::Connection,
        v1alpha1::{ConnectionLifecycle, authentication},
    },
    grants::{state::v1alpha1::ConnectionGrant, v1alpha1 as grants_v1},
    types::v1alpha1 as types,
};
use trogonai_proto::policy::subjects::v1alpha1::{PolicyRuleKind, policy_subject};

const RESPONSES_MODEL: &str = "gpt-4.1-2025-04-14";
const MESSAGES_MODEL: &str = "claude-sonnet-4-6";

struct Fixture {
    connection: Connection,
    grant: std::sync::Mutex<ConnectionGrant>,
    requests: AtomicUsize,
    counts: AtomicUsize,
    native: AtomicUsize,
    protocol: PersonalProtocol,
}

#[async_trait]
impl oauth::Authority for Fixture {
    async fn connection(&self, _: &types::ConnectionRef) -> Result<(Connection, u64), SessionRouteError> {
        Ok((self.connection.clone(), 7))
    }
    async fn grant(&self, _: &types::ConnectionGrantRef) -> Result<ConnectionGrant, SessionRouteError> {
        Ok(self.grant.lock().unwrap().clone())
    }
}

#[derive(Clone)]
struct Transport(Arc<Fixture>);
impl Transport {
    fn check(&self, request: SignedRelayRequest, streaming: bool) -> serde_json::Value {
        self.0.requests.fetch_add(1, Ordering::SeqCst);
        let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
        assert_eq!(request.method(), "POST");
        let header = |name: &str| {
            request
                .headers()
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        };
        assert!(header("authorization").is_none());
        assert!(header("signature").is_some());
        assert_eq!(
            header("accept"),
            Some(if streaming {
                "text/event-stream"
            } else {
                "application/json"
            })
        );
        assert!(header("signature-input").unwrap().contains("\"accept\""));
        match self.0.protocol {
            PersonalProtocol::Responses => {
                assert_eq!(
                    request.url(),
                    "https://relay.example.invalid/v1/connection-proxy/v1/responses"
                );
                assert!(header("anthropic-version").is_none());
                assert_eq!(
                    body,
                    json!({
                        "model": RESPONSES_MODEL, "input": "hello", "stream": streaming, "store": false,
                        "max_output_tokens": 4096
                    })
                );
                json!({
                    "object": "response", "status": "completed", "model": RESPONSES_MODEL,
                    "usage": {"input_tokens": 3, "output_tokens": 1},
                    "output": [{"type": "message", "status": "completed", "role": "assistant",
                        "content": [{"type": "output_text", "text": "hi"}]}]
                })
            }
            PersonalProtocol::Messages => {
                assert_eq!(
                    request.url(),
                    "https://relay.example.invalid/v1/connection-proxy/v1/messages"
                );
                assert_eq!(header("anthropic-version"), Some("2023-06-01"));
                assert!(header("signature-input").unwrap().contains("\"anthropic-version\""));
                assert_eq!(
                    body,
                    json!({
                        "model": MESSAGES_MODEL, "messages": [{"role": "user", "content": "hello"}],
                        "stream": streaming, "max_tokens": 4096
                    })
                );
                json!({
                    "type": "message", "role": "assistant", "model": MESSAGES_MODEL,
                    "usage": {"input_tokens": 3, "output_tokens": 1},
                    "stop_reason": "end_turn", "stop_sequence": null,
                    "content": [{"type": "text", "text": "hi"}]
                })
            }
        }
    }
}

impl oauth::StreamTransport for Transport {
    async fn open_stream(
        &self,
        request: SignedRelayRequest,
    ) -> Result<trogonai_harness_host::http::ResponseBody, oauth::RelayError> {
        if request.url().ends_with("/v1/messages?beta=true") {
            assert_eq!(request.body(), native::FIRST.as_bytes());
            assert!(
                request
                    .headers()
                    .iter()
                    .any(|(k, v)| k == "anthropic-beta" && v == "feature-one")
            );
            assert!(request.headers().iter().all(|(k, _)| k != "authorization"));
            self.0.native.fetch_add(1, Ordering::SeqCst);
            return Ok(Box::pin(futures_util::stream::iter(
                native::TOOL
                    .as_bytes()
                    .chunks(17)
                    .map(|chunk| Ok(axum::body::Bytes::from_static(chunk))),
            )));
        }
        let completed = self.check(request, true);
        let frames = match self.0.protocol {
            PersonalProtocol::Responses => vec![
                json!({"type":"response.created","response":{"status":"in_progress","model":RESPONSES_MODEL,"output":[]}}),
                json!({"type":"response.output_text.delta","delta":"h"}),
                json!({"type":"response.output_text.delta","delta":"i"}),
                json!({"type":"response.completed","response":completed}),
            ],
            PersonalProtocol::Messages => vec![
                json!({"type":"message_start","message":{"type":"message","role":"assistant","model":MESSAGES_MODEL,"content":[],"usage":{"input_tokens":3}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"h"}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"i"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                json!({"type":"message_stop"}),
            ],
        };
        Ok(Box::pin(futures_util::stream::iter(frames.into_iter().map(|frame| {
            let event = frame["type"].as_str().unwrap();
            Ok(axum::body::Bytes::from(format!("event: {event}\ndata: {frame}\n\n")))
        }))))
    }
}

impl RelayTransport for Transport {
    type Error = oauth::RelayError;
    async fn send(&self, request: SignedRelayRequest) -> Result<RelayFetchResponse, Self::Error> {
        if request.url().ends_with("?beta=true") {
            let response = if request.url().ends_with("/v1/messages/count_tokens?beta=true") {
                assert_eq!(request.body(), native::COUNT.as_bytes());
                native::TOKENS
            } else {
                assert!(request.url().ends_with("/v1/messages?beta=true"));
                assert_eq!(request.body(), native::FOLLOW_UP.as_bytes());
                native::ANSWER
            };
            self.0.native.fetch_add(1, Ordering::SeqCst);
            return Ok(RelayFetchResponse::new(
                200,
                vec![
                    ("trogon-connection-response".into(), b"upstream".to_vec()),
                    ("content-type".into(), b"application/json".to_vec()),
                ],
                response.as_bytes().to_vec(),
            ));
        }
        let response = if request.url().ends_with("/v1/messages/count_tokens") {
            assert_eq!(self.0.protocol, PersonalProtocol::Messages);
            assert!(
                request
                    .headers()
                    .iter()
                    .all(|(name, _)| !name.eq_ignore_ascii_case("authorization"))
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(request.body()).unwrap(),
                json!({
                    "model":MESSAGES_MODEL,"messages":[{"role":"user","content":"hello"}]
                })
            );
            self.0.counts.fetch_add(1, Ordering::SeqCst);
            json!({"input_tokens":3})
        } else {
            self.check(request, false)
        };
        Ok(RelayFetchResponse::new(
            200,
            vec![
                ("trogon-connection-response".into(), b"upstream".to_vec()),
                ("content-type".into(), b"application/json".to_vec()),
            ],
            serde_json::to_vec(&response).unwrap(),
        ))
    }
}

fn account(tenant: &TenantAccount, project: &str, protocol: PersonalProtocol) -> (Connection, PersonalRoute) {
    let mut current = Connection::default();
    current
        .resource_parent
        .get_or_insert_default()
        .project_id
        .get_or_insert_default()
        .value = project.into();
    current.id.get_or_insert_default().value = "personal".into();
    current.owner.get_or_insert_default().owner =
        Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: "fixture".into(),
            }
            .into(),
        })));
    current.lifecycle = ConnectionLifecycle::Active.into();
    let release = current.connector_release_ref.get_or_insert_default();
    release
        .resource_parent
        .get_or_insert_default()
        .connector_id
        .get_or_insert_default()
        .value = match protocol {
        PersonalProtocol::Responses => "responses".into(),
        PersonalProtocol::Messages => "messages".into(),
    };
    release.release_id.get_or_insert_default().value = "v1".into();
    release.definition_digest = types::Digest {
        algorithm: "sha256".into(),
        value: vec![1; 32],
    }
    .into();
    let app = current.provider_app_ref.get_or_insert_default();
    app.provider_app_id.get_or_insert_default().value = "app".into();
    app.resource_parent.get_or_insert_default().scope = Some(types::provider_app_parent::Scope::Project(Box::new(
        current.resource_parent.as_option().unwrap().clone(),
    )));
    let config = current.configuration.get_or_insert_default();
    let decoded = config.configuration.get_or_insert_default();
    decoded.contract_version = "1".into();
    decoded.provider_app_ref = app.clone().into();
    decoded.connector_release_ref = current.connector_release_ref.clone();
    decoded.actor_subject_kind = types::ProviderSubjectKind::User.into();
    decoded.authentication.get_or_insert_default().method =
        Some(authentication::Method::OauthAuthorizationGrant(Box::default()));
    config.configuration_bytes = decoded.encode_to_vec();
    config.configuration_digest = types::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(&config.configuration_bytes).to_vec(),
    }
    .into();
    let auth = current.authorization.get_or_insert_default();
    auth.authorization_generation = 2;
    auth.account_claim_id.get_or_insert_default().value = "claim".into();
    auth.attempt_id.get_or_insert_default().value = "consent".into();
    let account = auth.provider_account.get_or_insert_default();
    account.subject_kind = types::ProviderSubjectKind::User.into();
    account.fingerprint = types::ProviderAccountFingerprint {
        generation: 1,
        value: vec![3; 32],
    }
    .into();
    let mut credential = types::CredentialBinding {
        binding_generation: 1,
        ..Default::default()
    };
    credential.secret_ref.get_or_insert_default().id = "B".repeat(43);
    credential.role.get_or_insert_default().value = "access".into();
    let mut binding = types::ProxyBinding {
        credential_role: credential.role.clone(),
        relay_origin: "https://relay.example.invalid".into(),
        transport_profile: types::HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        ..Default::default()
    };
    binding.binding_id.get_or_insert_default().value = "binding".into();
    binding.api_destination_id.get_or_insert_default().value = "api".into();
    let upstream = binding.upstream.get_or_insert_default();
    upstream.host = "api.example.invalid".into();
    upstream.port = 443;
    auth.bindings.push(credential);
    let route = PersonalRoute {
        tenant: tenant.clone(),
        model: match protocol {
            PersonalProtocol::Responses => RESPONSES_MODEL.into(),
            PersonalProtocol::Messages => MESSAGES_MODEL.into(),
        },
        protocol,
        binding,
        app: app.clone(),
        connection: types::ConnectionRef {
            connection_id: current.id.clone(),
            configuration_digest: config.configuration_digest.clone(),
            connector_release_ref: current.connector_release_ref.clone(),
            resource_parent: current.resource_parent.clone(),
        },
    };
    (current, route)
}

#[tokio::test]
async fn personal_oauth_one_relay_call_and_one_sealed_outcome() {
    for streaming in [false, true] {
        run(None, PersonalProtocol::Responses, streaming).await;
        run(None, PersonalProtocol::Messages, streaming).await;
    }
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest"]
async fn personal_oauth_rpc_through_measured_guest() {
    let path = crate::guest_artifacts::required_component("trogonai-durable-bound-embed.wasm").unwrap();
    let bytes = std::fs::read(path).unwrap();
    let engine = trogonai_harness_wasmtime_host::engine().unwrap();
    let guest = ManagedComponent::compile(&engine, &bytes, ContentHash::of(&bytes)).unwrap();
    let guest = Arc::new(guest);
    for streaming in [false, true] {
        run(Some(guest.clone()), PersonalProtocol::Responses, streaming).await;
        run(Some(guest.clone()), PersonalProtocol::Messages, streaming).await;
    }
}

async fn run(guest: Option<Arc<ManagedComponent>>, protocol: PersonalProtocol, streaming: bool) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let stream = "MANAGED_SESSION_ROUTE";
    let prefix = "model-access.events.provider-connections";
    for (name, subject) in [
        (stream, format!("{prefix}.*.*")),
        (CUSTODY_STREAM, CUSTODY_SUBJECTS.into()),
        (PRIMARY_INVOCATIONS_STREAM, PRIMARY_INVOCATIONS_SUBJECTS.into()),
        (PRIMARY_COMPLETIONS_STREAM, primary_completion_subjects(&tenant)),
        (PROVIDER_VALIDATION_STREAM, PROVIDER_VALIDATION_SUBJECTS.into()),
    ] {
        js.create_stream(StreamConfig {
            name: name.into(),
            subjects: vec![subject],
            deny_purge: true,
            deny_delete: true,
            allow_atomic_publish: true,
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let project = "project";
    let (current, mut personal) = account(&tenant, project, protocol);
    if streaming {
        personal.binding.transport_profile = types::HttpTransportProfile::ModelSseHttpsV1.into();
    }
    let (expected, wrong) = match protocol {
        PersonalProtocol::Responses => (ProviderProtocol::OpenaiResponses, ProviderProtocol::AnthropicMessages),
        PersonalProtocol::Messages => (ProviderProtocol::AnthropicMessages, ProviderProtocol::OpenaiResponses),
    };
    let model = personal.model.clone();
    let mut route = ResolvedModelRoute::default();
    route.provider_model.get_or_insert_default().value = model.clone();
    let pin = route.catalog_pin.get_or_insert_default();
    let version = pin.version_ref.get_or_insert_default();
    version.model_id = model.clone();
    version.version = "1".into();
    let definition = pin.definition_digest.get_or_insert_default();
    definition.algorithm = "sha256".into();
    definition.value = Sha256::digest(model.as_bytes()).to_vec();
    let reader = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
    let other = SubjectPrincipal::from_tokens("person", "other").unwrap();
    route.protocol = Some(wrong.into());
    assert!(matches!(
        personal.bind(&reader, &current, &mut route),
        Err(SessionRouteError::Route)
    ));
    route.protocol = Some(expected.into());
    assert!(personal.bind(&other, &current, &mut route).is_err());
    personal.bind(&reader, &current, &mut route).unwrap();
    let mut changed = personal.clone();
    changed.binding.transport_profile = if streaming {
        types::HttpTransportProfile::FiniteBufferedHttpsV1
    } else {
        types::HttpTransportProfile::ModelSseHttpsV1
    }
    .into();
    let mut alternate = route.clone();
    changed.bind(&reader, &current, &mut alternate).unwrap();
    assert_ne!(
        alternate.credential_configuration_digest,
        route.credential_configuration_digest
    );
    let mut reconnect = current.clone();
    reconnect.authorization.get_or_insert_default().authorization_generation += 1;
    let mut replacement = route.clone();
    personal.bind(&reader, &reconnect, &mut replacement).unwrap();
    assert_ne!(
        replacement.credential_configuration_digest,
        route.credential_configuration_digest
    );
    reconnect.lifecycle = ConnectionLifecycle::Revoked.into();
    assert!(personal.bind(&reader, &reconnect, &mut replacement).is_err());
    let provider = ProviderConnectionHistory::new(js.get_stream(stream).await.unwrap(), prefix).unwrap();
    let (_, _, plan) = plan::managed(project, route.clone());
    let (mut session, routes) = ManagedSession::start(&js, &tenant, project, route, provider, guest).await;
    session.mark_ready(&routes).await;
    let expiry = SystemTime::now() + Duration::from_secs(90);
    let mut grant = ConnectionGrant {
        resource_parent: current.resource_parent.clone(),
        lifecycle: grants_v1::ConnectionGrantLifecycle::Activated.into(),
        ..Default::default()
    };
    grant.grant_id.get_or_insert_default().value = "grant".into();
    let terms = grant.terms.get_or_insert_default();
    terms.connection_ref = personal.connection.clone().into();
    terms.resource_parent = current.resource_parent.clone();
    terms.authorization_generation = 2;
    terms.mode = types::ConnectionUseMode::HttpProxy.into();
    terms.audience = grants_v1::ConnectionGrantAudience::HttpProxy.into();
    terms.proxy_binding = personal.binding.clone().into();
    terms.authority_ceiling.get_or_insert_default();
    let permit = terms.admitting_permit_ref.get_or_insert_default();
    permit.kind = PolicyRuleKind::ConnectionPermission.into();
    permit.stream_revision = 1;
    permit.subject.get_or_insert_default().subject = Some(policy_subject::Subject::Node(Box::new(
        trogonai_proto::hierarchy::v1alpha1::NodeId { value: project.into() },
    )));
    let timestamp = terms.expires_at.get_or_insert_default();
    let remaining = expiry.duration_since(UNIX_EPOCH).unwrap();
    timestamp.seconds = remaining.as_secs() as i64;
    timestamp.nanos = remaining.subsec_nanos() as i32;
    terms.confirmation_key_thumbprint = types::Digest {
        algorithm: "sha256".into(),
        value: URL_SAFE_NO_PAD.decode(session.relay_key.key_id()).unwrap(),
    }
    .into();
    let mut holder = grants_v1::SessionAttemptHolder {
        execution_attempt_id: "attempt".into(),
        ..Default::default()
    };
    holder.session_id.get_or_insert_default().value = session.history.key.session_id().into();
    holder.plan_digest = types::Digest {
        algorithm: "sha256".into(),
        value: session.digest.value.clone(),
    }
    .into();
    holder.agent_revision_ref = trogonai_proto::agents::agents::v1alpha1::AgentRevisionRef::decode_from_slice(
        &plan.agent_revision.encode_to_vec(),
    )
    .unwrap()
    .into();
    terms.holder = Some(grants_v1::connection_grant_terms::Holder::SessionAttempt(Box::new(
        holder,
    )));
    let reference = types::ConnectionGrantRef {
        resource_parent: grant.resource_parent.clone(),
        grant_id: grant.grant_id.clone(),
    };
    let fixture = Arc::new(Fixture {
        connection: current,
        grant: std::sync::Mutex::new(grant),
        requests: AtomicUsize::new(0),
        counts: AtomicUsize::new(0),
        native: AtomicUsize::new(0),
        protocol,
    });
    let relay = OAuthRelay::with_transport(
        personal.binding.relay_origin.clone(),
        session.relay_key.clone(),
        reference,
        personal.binding.binding_id.as_option().unwrap().clone(),
        expiry,
        Transport(fixture.clone()),
    )
    .unwrap();
    let oauth = PersonalOAuth {
        relay,
        route: personal,
        stores: fixture.clone(),
    };
    let mut mismatched = oauth.clone();
    mismatched.route = changed;
    let routes = routes.with_personal_oauth(mismatched);
    assert!(session.verify(&routes).await.is_err());
    let mut mismatched = oauth.clone();
    mismatched.route.protocol = match protocol {
        PersonalProtocol::Responses => PersonalProtocol::Messages,
        PersonalProtocol::Messages => PersonalProtocol::Responses,
    };
    let routes = routes.with_personal_oauth(mismatched);
    assert!(matches!(session.verify(&routes).await, Err(SessionRouteError::Route)));
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 0);
    let routes = Arc::new(routes.with_personal_oauth(oauth));
    let (_owner, live) = watch::channel(true);
    let policy = ApprovedPrimaryAccess {
        tenant: tenant.clone(),
        key: session.history.key.clone(),
        attempt: "attempt".into(),
        reader,
        audience: NatsToken::new("model-access").unwrap(),
        plan_digest: session.digest.value.as_slice().try_into().unwrap(),
        driver: plan::driver(&model),
        model,
        live,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    // The direct key is a control. Neither OAuth protocol may release it.
    let custody = SessionCustody::for_host(server.client().await, &tenant, project, "api.openai.com").await;
    assert!(session.verify(&routes).await.unwrap().credential().is_none());
    grants::harness::turn::check(&session, &routes, &policy, &custody).await;
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.native.load(Ordering::SeqCst),
        if session.guest.is_some() && streaming && protocol == PersonalProtocol::Messages {
            3
        } else {
            0
        }
    );
    assert_eq!(
        fixture.counts.load(Ordering::SeqCst),
        usize::from(session.guest.is_some() && streaming && protocol == PersonalProtocol::Messages)
    );
    fixture.grant.lock().unwrap().lifecycle = grants_v1::ConnectionGrantLifecycle::Revoked.into();
    assert!(matches!(
        session.verify(&routes).await,
        Err(SessionRouteError::Credential)
    ));
}
