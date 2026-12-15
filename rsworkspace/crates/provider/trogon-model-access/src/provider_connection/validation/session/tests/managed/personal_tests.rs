use super::super::Config as StreamConfig;
use super::*;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message as _;
use oauth::{OAuthRelay, PersonalOAuth, PersonalRoute};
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

const MODEL: &str = "gpt-4.1-2025-04-14";

struct Fixture {
    connection: Connection,
    grant: std::sync::Mutex<ConnectionGrant>,
    requests: AtomicUsize,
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

struct Transport(Arc<Fixture>);
impl RelayTransport for Transport {
    type Error = oauth::RelayError;
    async fn send(&self, request: SignedRelayRequest) -> Result<RelayFetchResponse, Self::Error> {
        self.0.requests.fetch_add(1, Ordering::SeqCst);
        let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
        assert_eq!(body["model"], MODEL);
        assert_eq!(body["input"], "hello");
        assert_eq!(body["stream"], false);
        assert_eq!(body["store"], false);
        Ok(RelayFetchResponse::new(200,vec![("trogon-connection-response".into(),b"upstream".to_vec()),("content-type".into(),b"application/json".to_vec())],serde_json::json!({
            "object":"response","status":"completed","model":MODEL,"usage":{"input_tokens":3,"output_tokens":1},
            "output":[{"type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"hi"}]}]
        }).to_string().into_bytes()))
    }
}

fn account(tenant: &TenantAccount, project: &str) -> (Connection, PersonalRoute) {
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
        .value = "responses".into();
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
        model: MODEL.into(),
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
    run(None).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest"]
async fn personal_oauth_rpc_through_measured_guest() {
    let path = crate::guest_artifacts::required_component("trogonai-durable-bound-embed.wasm").unwrap();
    let bytes = std::fs::read(path).unwrap();
    let engine = trogonai_harness_wasmtime_host::engine().unwrap();
    let guest = ManagedComponent::compile(&engine, &bytes, ContentHash::of(&bytes)).unwrap();
    run(Some(Arc::new(guest))).await;
}

async fn run(guest: Option<Arc<ManagedComponent>>) {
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
    let (current, personal) = account(&tenant, project);
    let mut route = ResolvedModelRoute::default();
    route.provider_model.get_or_insert_default().value = MODEL.into();
    route.protocol = Some(ProviderProtocol::OpenaiResponses.into());
    let registration = validator_registration(MODEL, &"A".repeat(43));
    route.catalog_pin = serde_json::from_value(
        serde_json::to_value(
            registration.configuration.allowed_models[0]
                .catalog_pin
                .as_option()
                .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let reader = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
    let other = SubjectPrincipal::from_tokens("person", "other").unwrap();
    assert!(personal.bind(&other, &current, &mut route).is_err());
    personal.bind(&reader, &current, &mut route).unwrap();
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
    let routes = Arc::new(routes.with_personal_oauth(PersonalOAuth {
        relay,
        route: personal,
        stores: fixture.clone(),
    }));
    let (_owner, live) = watch::channel(true);
    let policy = ApprovedPrimaryAccess {
        tenant: tenant.clone(),
        key: session.history.key.clone(),
        attempt: "attempt".into(),
        reader,
        audience: NatsToken::new("model-access").unwrap(),
        plan_digest: session.digest.value.as_slice().try_into().unwrap(),
        model: MODEL.into(),
        driver: plan::driver(MODEL),
        live,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let custody = SessionCustody::for_host(server.client().await, &tenant, project, "api.openai.com").await;
    assert!(session.verify(&routes).await.unwrap().credential().is_none());
    grants::harness::turn::check(&session, &routes, &policy, &custody).await;
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
    fixture.grant.lock().unwrap().lifecycle = grants_v1::ConnectionGrantLifecycle::Revoked.into();
    assert!(matches!(
        session.verify(&routes).await,
        Err(SessionRouteError::Credential)
    ));
}
