//! Docker-backed OAuth refresh and recovery over OpenBao and JetStream.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use buffa::{MessageField, MessageName as _};
use tokio_util::sync::CancellationToken;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::{CommandExecution, ReadFrom, ReadStreamRequest, StreamEvent, StreamRead as _};
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{
    KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyOperationError, KeyPurpose,
    KeyRef, KeyState, TenantId,
};
use trogon_key_management_openbao::{ExecuteHttp, OpenBaoTransit, no_redirect_client};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::{
    OpenBaoSecretStore, OpenBaoTransport, SecretStoreTokenSetGet, TokenSetRef, TokenSetStoreError,
};
use trogon_std::SecretString;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuthorizationAttemptId, AuthorizationAttemptRef, CleanupObligationKind, ConnectionHealthReason,
    ConnectionId, CredentialOperationId, CredentialResourceParent, GrantedAuthority, ProjectResourceParent,
    ProviderScope, ScopeEvidence, StagePromotionBinding, StagePromotionProtection, access_expiry::Evidence,
    credential_resource_parent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialInvalidated, CredentialLifecycle, CredentialRefreshCommitted, CredentialRefreshDispatched,
    CredentialRefreshOutcomeUnknown, CredentialTokenSetPromoted, InvalidateCredential, PromoteTokenBundle,
    RefreshTrigger, TokenBundle,
};
use zeroize::Zeroizing;

use crate::broker_credential_history::{
    CredentialHistoryStore, CredentialHistoryStoreConfig, CredentialHistorySubjects, InvalidateCredentialCommand,
    PromoteTokenSet, credential_history_stream_id,
};
use crate::broker_token_envelope::{
    KsmTokenSetEnvelope, TokenSetKeySelectionError, TokenSetKeySeries, TokenSetKeySeriesSource,
};
use crate::provider_grants::{
    AuthorizationCodeRequest, EgressPolicy, ProviderOperation, ReqwestProviderHttp, VerifiedWriteAheadIntent,
    test_support_tests::{FIXTURE_CLIENT_ID, LoopbackRefreshProvider},
};

use super::*;

use crate::broker::acquisition::{AcceptAcquisition, RecordDispatch};
use crate::broker::custody::ClaimCustodyOperation;
use crate::broker::custody_admission::ScopedCustodyCredentialHistory;
use crate::broker::startup::{NativeOAuthRecovery, NativeOAuthRecoveryProgress};
use crate::broker::store::{BrokerStoreConfig, BrokerStores, acquisition_stream_id, custody_stream_id};
use crate::openbao_fixture::{OpenBaoFixture, provision_transit, scoped_token};
use async_nats::jetstream::kv;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, ConnectionRef, ProxyBindingRef,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CredentialRefreshRecoveryInputs, CredentialRefreshRef, RefreshRequestedScope,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionId, AcquisitionRef, ConnectorCredentialUse, connector_credential_use,
};

type History = CredentialHistoryStore<JetStreamStore<CredentialHistorySubjects>>;
type Envelope = KsmTokenSetEnvelope<FixedKeySeries, InMemoryKeyManagement>;

/// Reads through the real OpenBao store while recording the correlation id the
/// recovery path scopes the read to. `OpenBaoReleaseReader` is the production
/// correlated reader; its AppRole/child-token setup is outside this CAS proof.
#[derive(Clone)]
struct CorrelatedOpenBao {
    store: OpenBaoSecretStore,
    correlations: std::sync::Arc<std::sync::Mutex<Vec<trogon_credential_domain::AuditCorrelationId>>>,
}

impl CorrelatedOpenBao {
    fn new(store: OpenBaoSecretStore) -> Self {
        Self {
            store,
            correlations: std::sync::Arc::default(),
        }
    }
}

impl SecretStoreTokenSetGet for CorrelatedOpenBao {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        correlation_id: &trogon_credential_domain::AuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        self.correlations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(correlation_id.clone());
        self.store.get_token_set(token_set, correlation_id).await
    }
}

#[derive(Clone)]
struct FixedKeySeries {
    key_ref: KeyRef,
}

impl TokenSetKeySeriesSource for FixedKeySeries {
    async fn select(
        &self,
        binding: &TokenSetSealBinding,
        generation: Option<NonZeroU32>,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        let generation = generation.unwrap_or(NonZeroU32::new(1).expect("generation"));
        TokenSetKeySeries::new(&binding.tenant_id, generation.get(), self.key_ref.clone())
    }
}

fn test_envelope() -> Envelope {
    let key_ref = KeyRef::new("token-set-key").expect("key ref");
    let kms = InMemoryKeyManagement::default();
    kms.install_key(
        key_ref.clone(),
        TenantId::new("tenant-node").expect("tenant"),
        KeyPurpose::new("sealing").expect("purpose"),
        Zeroizing::new([7u8; 32]),
    )
    .expect("install key");
    KsmTokenSetEnvelope::new(FixedKeySeries { key_ref }, kms)
}

fn granted() -> GrantedAuthority {
    GrantedAuthority {
        scopes: vec![ProviderScope {
            value: "read".to_owned(),
        }],
        resource_refs: Vec::new(),
        evidence: ScopeEvidence::ProviderReported.into(),
    }
}

fn token_bundle(version: u64) -> TokenBundle {
    TokenBundle {
        secret_version_ref: MessageField::some(SecretVersionRef {
            secret: MessageField::some(secret_ref()),
            version,
        }),
        refresh_token_expires_at: MessageField::default(),
        granted_authority: MessageField::some(granted()),
        access_expiry: MessageField::some(AccessExpiry {
            evidence: Some(Evidence::Unknown(Box::default())),
        }),
    }
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project-1".to_owned(),
        }),
    }
}

fn parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project()))),
    }
}

fn connection_id() -> ConnectionId {
    ConnectionId {
        value: "connection-1".to_owned(),
    }
}

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: "attempt-1".to_owned(),
        }),
        resource_parent: MessageField::some(project()),
    }
}

fn staged_ref() -> SecretRef {
    SecretRef { id: "b".repeat(43) }
}

fn protection() -> StagePromotionProtection {
    StagePromotionProtection {
        binding: MessageField::some(StagePromotionBinding {
            attempt_ref: MessageField::some(attempt_ref()),
            staged_bundle_ref: MessageField::some(SecretVersionRef {
                secret: MessageField::some(staged_ref()),
                version: 1,
            }),
            connection_id: MessageField::some(connection_id()),
            authorization_generation: 1,
        }),
        stage_stream_revision: 1,
    }
}

async fn open_history(server: &JetStreamTestServer) -> History {
    CredentialHistoryStore::open(server.jetstream().await, CredentialHistoryStoreConfig::new(parent()))
        .await
        .expect("open credential history")
}

async fn promote(history: &History) {
    let command = PromoteTokenSet {
        stream_id: credential_history_stream_id(&parent(), &secret_ref()).expect("stream id"),
        command: PromoteTokenBundle {
            secret_ref: MessageField::some(secret_ref()),
            connection_id: MessageField::some(connection_id()),
            attempt_ref: MessageField::some(attempt_ref()),
            staged_secret_ref: MessageField::some(staged_ref()),
            bundle_generation: 1,
            bundle: MessageField::some(token_bundle(1)),
            resource_parent: MessageField::some(parent()),
            promotion_protection: MessageField::some(protection()),
        },
    };
    CommandExecution::new(history.inner(), &command)
        .execute()
        .await
        .expect("promote token set");
}

async fn dispatch(history: &History, operation: &str, fence: u64) {
    history
        .append_dispatched(RefreshDispatch {
            secret_ref: secret_ref(),
            operation_id: CredentialOperationId {
                value: operation.to_owned(),
            },
            expected_bundle_generation: 1,
            fence,
            trigger: RefreshTrigger::Proactive,
            sender_expires_at: UNIX_EPOCH + Duration::from_secs(NOW + 60),
        })
        .await
        .expect("append dispatch");
}

async fn mark_outcome_unknown(history: &History, operation: &str) {
    history
        .append_outcome_unknown(
            secret_ref(),
            CredentialOperationId {
                value: operation.to_owned(),
            },
        )
        .await
        .expect("append outcome unknown");
}

fn plaintext(generation: u64, operation: &str, fence: u64, scopes: &[&str]) -> TokenSetPlaintext {
    TokenSetPlaintext {
        access_token: SecretString::new("access-token").expect("access"),
        refresh_token: Some(SecretString::new("refresh-token").expect("refresh")),
        token_type: "Bearer".to_owned(),
        access_expiry: AccessExpiry {
            evidence: Some(Evidence::Unknown(Box::default())),
        },
        refresh_token_expires_at: None,
        earliest_refresh_at: None,
        granted_scope: Some(scopes.iter().map(|scope| (*scope).to_owned()).collect()),
        issuer: "https://issuer.example".to_owned(),
        resource: Some("https://mcp.example".to_owned()),
        bundle_generation: generation,
        operation_id: operation.to_owned(),
        fence,
    }
}

async fn seal(envelope: &Envelope, generation: u64, operation: &str, fence: u64, scopes: &[&str]) -> Vec<u8> {
    envelope
        .seal(
            &plaintext(generation, operation, fence, scopes),
            &seal_binding(generation),
            &correlation(),
        )
        .await
        .expect("seal token set")
}

async fn write_successor(
    store: &OpenBaoSecretStore,
    envelope: &Envelope,
    operation: &str,
    fence: u64,
    scopes: &[&str],
) -> RotatedTokenSet {
    let sealed = seal(envelope, 2, operation, fence, scopes).await;
    SecretStoreTokenSetRotation::new(OpenBaoSecretStore::clone(store))
        .compare_and_set(TokenSetRotation {
            secret_ref: secret_ref(),
            expected_store_ref: store_ref(1),
            correlation_id: trogon_credential_domain::AuditCorrelationId::new(correlation().value)
                .expect("correlation"),
            new_generation: 2,
            operation_id: CredentialOperationId {
                value: operation.to_owned(),
            },
            fence,
            sealed_value: sealed,
        })
        .await
        .expect("compare-and-set successor")
}

fn recovery_request(operation: &str, fence: u64) -> RecoveryRequest {
    RecoveryRequest {
        secret_ref: secret_ref(),
        operation_id: CredentialOperationId {
            value: operation.to_owned(),
        },
        expected_bundle_generation: 1,
        fence,
        requested_scope: Some(vec!["read".to_owned()]),
        store_ref: store_ref(1),
        seal_binding: seal_binding(2),
        correlation_id: correlation(),
    }
}

fn recover(
    history: History,
    store: CorrelatedOpenBao,
    envelope: Envelope,
) -> CredentialHistoryRecovery<History, StoreTokenSetCandidate<CorrelatedOpenBao, Envelope>> {
    CredentialHistoryRecovery::new(history, StoreTokenSetCandidate::new(store, envelope))
}

struct FixedBindings {
    selected: SelectedCredential,
}

impl CredentialBindingSource for FixedBindings {
    async fn select(
        &self,
        _request: &crate::broker::ports::CustodyMaterialRequest,
    ) -> Result<SelectedCredential, BindingError> {
        Ok(self.selected.clone())
    }
}

fn selected_at(version: u64, generation: u64) -> SelectedCredential {
    SelectedCredential {
        secret_ref: secret_ref(),
        store_ref: store_ref(version),
        binding: CredentialBinding {
            role: MessageField::default(),
            secret_ref: MessageField::some(secret_ref()),
            binding_generation: 1,
            borrowed: false,
        },
        lifecycle: CredentialLifecycle::Active,
        bundle_generation: generation,
        last_fence: 2,
        unsettled_refresh: false,
        seal_binding: seal_binding(generation),
    }
}

async fn history_events(history: &History) -> Vec<StreamEvent> {
    let stream_id = credential_history_stream_id(&parent(), &secret_ref()).expect("stream id");
    history
        .inner()
        .read_stream(ReadStreamRequest {
            stream_id: &stream_id,
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read history")
        .events
}

#[derive(Clone)]
struct RefreshTrace {
    started: std::time::Instant,
    steps: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl RefreshTrace {
    fn new() -> Self {
        Self {
            started: std::time::Instant::now(),
            steps: Arc::default(),
        }
    }

    fn record(&self, component: &str, operation: &str, outcome: impl std::fmt::Display) {
        self.steps.lock().expect("trace steps").push(serde_json::json!({
            "elapsed_us": self.started.elapsed().as_micros(),
            "component": component,
            "operation": operation,
            "outcome": outcome.to_string(),
        }));
    }

    async fn observe_event(&self, history: &History, expected: &str, operation: &str) {
        let events = history_events(history).await;
        let latest = events.last().expect("persisted history event");
        assert_eq!(latest.event.r#type, expected);
        self.record(
            "JetStream",
            operation,
            format!("Persisted at position {}", latest.stream_position),
        );
    }
}

struct TracedTransit {
    client: reqwest::Client,
    trace: RefreshTrace,
}

impl ExecuteHttp for TracedTransit {
    type Error = reqwest::Error;

    async fn execute(&self, request: reqwest::Request) -> Result<reqwest::Response, Self::Error> {
        let operation = match request.url().path() {
            "/v1/token-set-test/encrypt/sealing" => "Wrap data-encryption key",
            "/v1/token-set-test/decrypt/sealing" => "Unwrap data-encryption key",
            _ => "Transit request",
        };
        let response = self.client.execute(request).await?;
        self.trace.record(
            "OpenBao Transit",
            operation,
            format!("HTTP {}", response.status().as_u16()),
        );
        Ok(response)
    }
}

#[derive(Clone)]
struct TracedTokenStore {
    inner: OpenBaoSecretStore,
    trace: RefreshTrace,
}

impl SecretStoreTokenSetGet for TracedTokenStore {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        correlation_id: &trogon_credential_domain::AuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        let material = self.inner.get_token_set(token_set, correlation_id).await?;
        self.trace.record(
            "OpenBao KV v2",
            "Read encrypted token set",
            format!("Version {}", token_set.version().get()),
        );
        Ok(material)
    }
}

impl SecretStoreTokenSetCompareAndSet for TracedTokenStore {
    async fn compare_and_set_token_set(
        &self,
        expected: &TokenSetRef,
        material: SecretString,
        correlation_id: &trogon_credential_domain::AuditCorrelationId,
    ) -> Result<TokenSetRef, SecretStoreCasError> {
        let next = self
            .inner
            .compare_and_set_token_set(expected, material, correlation_id)
            .await?;
        self.trace.record(
            "OpenBao KV v2",
            "Compare-and-set encrypted token set",
            format!("Version {} → {}", expected.version().get(), next.version().get()),
        );
        Ok(next)
    }
}

struct TracedOAuth {
    inner: ReqwestProviderHttp,
    history: History,
    trace: RefreshTrace,
}

#[async_trait::async_trait]
impl ProviderHttp for TracedOAuth {
    async fn post(&self, request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        self.trace
            .observe_event(
                &self.history,
                CredentialRefreshDispatched::FULL_NAME,
                "Verify refresh dispatch before provider call",
            )
            .await;
        let response = self.inner.post(request).await?;
        self.trace
            .record("Local OAuth", "POST /token", format!("HTTP {}", response.status));
        Ok(response)
    }
}

struct RefreshKeyAdmission {
    paused: Arc<AtomicBool>,
}

impl KeyAdmissionView for RefreshKeyAdmission {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        let admission = if self.paused.load(Ordering::SeqCst) {
            KeyAdmission::Paused
        } else {
            KeyAdmission::Enabled
        };
        Ok(KeyBinding::new(
            key.clone(),
            TenantId::new(tenant().value).expect("tenant"),
            KeyPurpose::new("sealing").expect("purpose"),
            KeyState::Active,
            admission,
            KeyBackendLifecycle::Active,
            vec![KeyCapability::EnvelopeWrapping],
        ))
    }
}

#[tokio::test]
async fn oauth_http_refresh_commits_through_docker_openbao_and_jetstream() {
    let trace = RefreshTrace::new();
    let openbao = OpenBaoFixture::start().await;
    trace.record("Docker", "Start OpenBao", "Ready");
    let nats = JetStreamTestServer::start().await;
    let history = open_history(&nats).await;
    trace.record("Docker", "Start NATS and open credential history", "Ready");
    let redirect = url::Url::parse("http://127.0.0.1:18206/callback").expect("registered callback");
    let provider = LoopbackRefreshProvider::start_unconnected(redirect.clone()).await;
    trace.record(
        "Local OAuth",
        "Start authorization, token and resource endpoints",
        "Ready",
    );
    let client = no_redirect_client().expect("local OpenBao client");
    provision_transit(&client, &openbao.address).await;
    let transit_token = scoped_token(
        &client,
        &openbao.address,
        "test-transit",
        r#"
        path "token-set-test/config/keys" { capabilities = ["read"] }
        path "token-set-test/encrypt/sealing" { capabilities = ["update"] }
        path "token-set-test/decrypt/sealing" { capabilities = ["update"] }
    "#,
    )
    .await;
    let store_token = scoped_token(
        &client,
        &openbao.address,
        "test-token-set",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../devops/openbao/policies/token-set-runtime.hcl"
        )),
    )
    .await;
    let store = OpenBaoSecretStore::new(
        &openbao.address,
        store_token.as_str(),
        OpenBaoTransport::PlaintextAllowed,
    )
    .expect("scoped token-set store");
    trace.record(
        "OpenBao",
        "Configure Transit key and scoped identities",
        "Separate KV and Transit policies active",
    );
    let store = TracedTokenStore {
        inner: store,
        trace: trace.clone(),
    };

    let paused = Arc::new(AtomicBool::new(false));
    let transit_url = url::Url::parse(&openbao.address).expect("OpenBao address");
    let key_ref = KeyRef::new("token-set-key").expect("key ref");
    let envelope = || {
        let mut transit = OpenBaoTransit::with_http(
            TracedTransit {
                client: client.clone(),
                trace: trace.clone(),
            },
            transit_url.clone(),
            transit_token.clone(),
            Duration::from_secs(5),
            RefreshKeyAdmission {
                paused: Arc::clone(&paused),
            },
        )
        .expect("scoped Transit adapter");
        transit
            .bind_key(key_ref.clone(), "token-set-test".to_owned(), "sealing".to_owned())
            .expect("bind local Transit key");
        KsmTokenSetEnvelope::new(
            FixedKeySeries {
                key_ref: key_ref.clone(),
            },
            transit,
        )
    };
    let reader = envelope();
    let mut initial = plaintext(1, "initial", 1, &["read"]);
    let verifier = "abcdefghijklmnopqrstuvwxyz0123456789-ABCDE";
    let code = provider.request_code(&client, &redirect, verifier).await;
    let tokens = ProviderGrantEffects::new(
        ReqwestProviderHttp::with_policy(EgressPolicy::fixture()).expect("OAuth client"),
        || UNIX_EPOCH + Duration::from_secs(NOW),
    )
    .authorization_code(AuthorizationCodeRequest {
        intent: VerifiedWriteAheadIntent::from_custody("fixture-authorization", ProviderOperation::AuthorizationCode),
        token_endpoint: provider.endpoint.clone(),
        client_authentication: ClientAuthentication::None {
            client_id: Some(FIXTURE_CLIENT_ID.to_owned()),
        },
        code,
        code_verifier: SecretString::new(verifier).expect("fixture verifier"),
        redirect_uri: redirect.to_string(),
        resource: None,
        fixed_parameters: Vec::new(),
        response: profile().response,
    })
    .await
    .expect("exchange the new grant over HTTP");
    trace.record(
        "Local OAuth",
        "Authorize and exchange the PKCE code over HTTP",
        "Initial grant issued",
    );
    initial.access_token = tokens.access_token;
    initial.access_expiry = tokens.access_expiry;
    initial.refresh_token = tokens.refresh_token;
    initial.refresh_token_expires_at = tokens.refresh_token_expires_at;
    initial.granted_scope = tokens.granted_scope;
    let sealed = reader
        .seal(&initial, &seal_binding(1), &correlation())
        .await
        .expect("seal with Transit");
    openbao.provision(&store_ref(1), &sealed).await;
    trace.record("OpenBao KV v2", "Write starting encrypted token set", "Version 1");
    promote(&history).await;
    trace
        .observe_event(
            &history,
            CredentialTokenSetPromoted::FULL_NAME,
            "Promote seeded token set",
        )
        .await;

    let mut selected = selected_at(1, 1);
    selected.binding = binding();
    selected.last_fence = 1;
    let profile = RefreshProfile {
        token_endpoint: provider.endpoint.clone(),
        store_ref: selected.store_ref.clone(),
        seal_binding: selected.seal_binding.clone(),
        granted_authority: granted(),
        ..profile()
    };
    let coordinator = RefreshCoordinator::new(
        HistoryCheckedBindings::new(FixedBindings { selected }, history.clone()),
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        envelope(),
        envelope(),
        history.clone(),
        SecretStoreTokenSetRotation::new(store.clone()),
        FakeProfiles { profile },
        ProviderGrantEffects::new(
            TracedOAuth {
                inner: ReqwestProviderHttp::with_policy(EgressPolicy::fixture()).expect("OAuth client"),
                history: history.clone(),
                trace: trace.clone(),
            },
            || UNIX_EPOCH + Duration::from_secs(NOW),
        ),
        FixedEpochClock::from_secs(NOW),
    );
    let refresh = refresh_request();
    trace.record("Custody", "Request refresh for admitted credential", "Generation 1");
    let settlement = coordinator
        .refresh(refresh.clone())
        .await
        .expect("refresh through HTTP and persist");
    let RefreshSettlement::Committed {
        bundle_generation,
        secret_version_ref,
    } = settlement
    else {
        panic!("expected a committed refresh");
    };
    assert_eq!(bundle_generation, 2);
    assert_eq!(secret_version_ref.version, 2);
    trace
        .observe_event(
            &history,
            CredentialRefreshCommitted::FULL_NAME,
            "Commit successor credential",
        )
        .await;
    let refresh_calls = provider.requests();
    assert_eq!(refresh_calls, 1);

    let store_correlation =
        trogon_credential_domain::AuditCorrelationId::new(correlation().value).expect("store correlation");
    let SecretMaterial::Plaintext(stored) = store
        .get_token_set(&store_ref(2), &store_correlation)
        .await
        .expect("read committed OpenBao version")
    else {
        panic!("expected sealed token set")
    };
    let encoded = STANDARD.decode(stored.as_str()).expect("decode sealed successor");
    let opened = reader
        .open(&encoded, &seal_binding(2), &correlation())
        .await
        .expect("open successor with Transit");
    assert_eq!(opened.bundle_generation, 2);
    let resource = client
        .get(provider.resource_url())
        .bearer_auth(opened.access_token.as_str())
        .send()
        .await
        .expect("send authenticated resource read")
        .error_for_status()
        .expect("use rotated access token");
    let resource_status = resource.status().as_u16();
    let resource: serde_json::Value = resource.json().await.expect("decode fixture account");
    assert_eq!(resource["account"], "fixture-account");
    trace.record(
        "Local OAuth",
        "GET /resource with refreshed access",
        format!("HTTP {resource_status}"),
    );

    assert!(matches!(
        coordinator.refresh(refresh).await,
        Err(BrokerMaterialError::StaleGeneration)
    ));
    let refresh_calls_after_retry = provider.requests();
    assert_eq!(refresh_calls_after_retry, refresh_calls);
    trace.record(
        "Custody",
        "Retry the stale refresh request",
        "StaleGeneration, zero additional provider calls",
    );
    paused.store(true, Ordering::SeqCst);
    trace.record("Test harness", "Pause the selected key in fixture admission", "Paused");
    assert!(matches!(
        reader.open(&encoded, &seal_binding(2), &correlation()).await,
        Err(TokenSetOpenError::KeyDenied)
    ));
    trace.record("Custody", "Attempt to reopen the stored successor", "KeyDenied");

    let events = history_events(&history).await;
    assert_eq!(events.len(), 3);
    assert_eq!(events[1].event.r#type, CredentialRefreshDispatched::FULL_NAME);
    assert_eq!(events[2].event.r#type, CredentialRefreshCommitted::FULL_NAME);

    let event_receipts: Vec<_> = events
        .into_iter()
        .map(|event| {
            serde_json::json!({
                "position": event.stream_position.to_string(),
                "recorded_at": event.recorded_at.to_rfc3339(),
                "event_type": event.event.r#type,
            })
        })
        .collect();
    let ledger = serde_json::json!({
        "jetstream_events": event_receipts,
        "timeline": *trace.steps.lock().expect("trace steps"),
        "provider_refresh_calls": refresh_calls,
        "provider_refresh_calls_after_stale_retry": refresh_calls_after_retry,
        "committed_generation": bundle_generation,
        "openbao_kv_version": secret_version_ref.version,
        "transit_opened_generation": opened.bundle_generation,
        "resource_http_status": resource_status,
        "stale_retry": "StaleGeneration",
        "paused_key_reopen": "KeyDenied",
    });
    println!("OAUTH_EVENT_LEDGER {ledger}");
}

#[tokio::test]
async fn openbao_lost_ack_recovers_the_exact_successor_and_releases_only_after_commit() {
    let openbao = OpenBaoFixture::start().await;
    let server = JetStreamTestServer::start().await;
    let history = open_history(&server).await;
    let envelope = test_envelope();

    let initial = seal(&envelope, 1, "initial", 1, &["read"]).await;
    openbao.provision(&store_ref(1), &initial).await;
    promote(&history).await;
    dispatch(&history, "refresh-1", 2).await;
    let rotated = write_successor(&openbao.store, &envelope, "refresh-1", 2, &["read"]).await;
    assert_eq!(rotated.secret_version_ref.version, 2);

    let checked = HistoryCheckedBindings::new(
        FixedBindings {
            selected: selected_at(2, 2),
        },
        history.clone(),
    );
    let request = request(recipient(&recipient_key().public_key()));
    assert_eq!(
        checked.select(&request).await.expect_err("uncommitted successor"),
        BindingError::Stale
    );

    let correlated = CorrelatedOpenBao::new(openbao.store.clone());
    let recovery = recover(history.clone(), correlated.clone(), test_envelope());
    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("recover"),
        RecoveryOutcome::Committed { bundle_generation: 2 }
    );
    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("retry the committed dispatch"),
        RecoveryOutcome::Committed { bundle_generation: 2 }
    );
    for (operation, fence) in [("different-refresh", 2), ("refresh-1", 3)] {
        assert_eq!(
            recovery
                .recover(recovery_request(operation, fence), granted())
                .await
                .expect("query another dispatch"),
            RecoveryOutcome::NotUnsettled
        );
    }
    assert!(
        correlated
            .correlations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|actual| actual.as_str() == correlation().value.as_str()),
        "the candidate read must carry the recovery correlation id"
    );

    let snapshot = history.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.bundle_generation, Some(2));
    assert_eq!(
        credential.current_version.as_option().map(|version| version.version),
        Some(2)
    );
    assert!(credential.unsettled_refresh.is_unset());

    let selected = checked.select(&request).await.expect("committed successor");
    assert_eq!(selected.bundle_generation, 2);
    assert_eq!(selected.store_ref.version().get(), 2);
    assert!(!selected.unsettled_refresh);

    let checked_old = HistoryCheckedBindings::new(
        FixedBindings {
            selected: selected_at(1, 1),
        },
        history,
    );
    assert_eq!(
        checked_old.select(&request).await.expect_err("superseded generation"),
        BindingError::Stale
    );
}

#[tokio::test]
async fn openbao_recovery_refuses_a_successor_sealed_for_another_operation() {
    let openbao = OpenBaoFixture::start().await;
    let server = JetStreamTestServer::start().await;
    let history = open_history(&server).await;
    let envelope = test_envelope();

    let initial = seal(&envelope, 1, "initial", 1, &["read"]).await;
    openbao.provision(&store_ref(1), &initial).await;
    promote(&history).await;
    dispatch(&history, "refresh-1", 2).await;
    mark_outcome_unknown(&history, "refresh-1").await;
    write_successor(&openbao.store, &envelope, "another-operation", 2, &["read"]).await;

    let recovery = recover(
        history.clone(),
        CorrelatedOpenBao::new(openbao.store.clone()),
        test_envelope(),
    );
    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("recover"),
        RecoveryOutcome::ReconnectRequired
    );

    let snapshot = history.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert_eq!(
        credential
            .invalidation_reason
            .as_ref()
            .and_then(|reason| reason.as_known()),
        Some(ConnectionHealthReason::RefreshOutcomeLost)
    );
    assert!(
        credential
            .open_cleanup_debt
            .iter()
            .any(|kind| kind.as_known() == Some(CleanupObligationKind::ProviderRevokeResidual))
    );

    let events = history_events(&history).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event.r#type == CredentialRefreshDispatched::FULL_NAME)
            .count(),
        1,
        "recovery must not redispatch"
    );
    assert!(
        !events
            .iter()
            .any(|event| event.event.r#type == CredentialRefreshCommitted::FULL_NAME),
        "an unattributed successor must not be committed"
    );
}

#[tokio::test]
async fn openbao_recovery_refuses_a_successor_sealed_for_another_fence() {
    let openbao = OpenBaoFixture::start().await;
    let server = JetStreamTestServer::start().await;
    let history = open_history(&server).await;
    let envelope = test_envelope();

    let initial = seal(&envelope, 1, "initial", 1, &["read"]).await;
    openbao.provision(&store_ref(1), &initial).await;
    promote(&history).await;
    dispatch(&history, "refresh-1", 2).await;
    mark_outcome_unknown(&history, "refresh-1").await;
    write_successor(&openbao.store, &envelope, "refresh-1", 3, &["read"]).await;

    let recovery = recover(
        history.clone(),
        CorrelatedOpenBao::new(openbao.store.clone()),
        test_envelope(),
    );
    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("recover"),
        RecoveryOutcome::ReconnectRequired
    );

    let snapshot = history.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert_eq!(
        credential
            .invalidation_reason
            .as_ref()
            .and_then(|reason| reason.as_known()),
        Some(ConnectionHealthReason::RefreshOutcomeLost)
    );
}

#[tokio::test]
async fn openbao_recovery_marks_a_wider_candidate_as_authority_widened() {
    let openbao = OpenBaoFixture::start().await;
    let server = JetStreamTestServer::start().await;
    let history = open_history(&server).await;
    let envelope = test_envelope();

    let initial = seal(&envelope, 1, "initial", 1, &["read"]).await;
    openbao.provision(&store_ref(1), &initial).await;
    promote(&history).await;
    dispatch(&history, "refresh-1", 2).await;
    mark_outcome_unknown(&history, "refresh-1").await;
    write_successor(&openbao.store, &envelope, "refresh-1", 2, &["admin"]).await;

    let recovery = recover(
        history.clone(),
        CorrelatedOpenBao::new(openbao.store.clone()),
        test_envelope(),
    );
    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("recover"),
        RecoveryOutcome::ReconnectRequired
    );

    let snapshot = history.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert_eq!(
        credential
            .invalidation_reason
            .as_ref()
            .and_then(|reason| reason.as_known()),
        Some(ConnectionHealthReason::AuthorityWidened)
    );
    assert!(
        credential
            .open_cleanup_debt
            .iter()
            .any(|kind| kind.as_known() == Some(CleanupObligationKind::ProviderRevokeResidual))
    );
}

#[tokio::test]
async fn openbao_recovery_without_a_candidate_records_outcome_lost() {
    let openbao = OpenBaoFixture::start().await;
    let server = JetStreamTestServer::start().await;
    let history = open_history(&server).await;
    let envelope = test_envelope();

    let initial = seal(&envelope, 1, "initial", 1, &["read"]).await;
    openbao.provision(&store_ref(1), &initial).await;
    promote(&history).await;
    dispatch(&history, "refresh-1", 2).await;
    mark_outcome_unknown(&history, "refresh-1").await;

    let recovery = recover(
        history.clone(),
        CorrelatedOpenBao::new(openbao.store.clone()),
        test_envelope(),
    );
    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("recover"),
        RecoveryOutcome::ReconnectRequired
    );

    let snapshot = history.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert_eq!(
        credential
            .invalidation_reason
            .as_ref()
            .and_then(|reason| reason.as_known()),
        Some(ConnectionHealthReason::RefreshOutcomeLost)
    );
    assert!(
        credential
            .open_cleanup_debt
            .iter()
            .any(|kind| kind.as_known() == Some(CleanupObligationKind::ProviderRevokeResidual))
    );
}

#[tokio::test]
async fn openbao_expired_sender_without_a_successor_is_fenced_through_the_broker_recovery_entry() {
    let openbao = OpenBaoFixture::start().await;
    let server = JetStreamTestServer::start().await;
    let history = open_history(&server).await;
    let envelope = test_envelope();

    let initial = seal(&envelope, 1, "initial", 1, &["read"]).await;
    openbao.provision(&store_ref(1), &initial).await;
    promote(&history).await;
    dispatch(&history, "refresh-1", 2).await;

    let provider_http = FakeProviderHttp::new(provider_response(200, "{}"));
    let correlated = CorrelatedOpenBao::new(openbao.store.clone());
    let recovery = CustodyRefreshDispatch::new(
        FixedBindings {
            selected: selected_at(1, 1),
        },
        correlated.clone(),
        FakeKeyPolicy::new(Vec::new()),
        test_envelope(),
        test_envelope(),
        history.clone(),
        SecretStoreTokenSetRotation::new(openbao.store.clone()),
        FakeProfiles { profile: profile() },
        ProviderGrantEffects::new(provider_http.clone(), || UNIX_EPOCH + Duration::from_secs(NOW)),
        FixedEpochClock::from_secs(NOW),
        StoreTokenSetCandidate::new(correlated, test_envelope()),
    );

    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("recover"),
        RecoveryOutcome::ReconnectRequired
    );

    let snapshot = history.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert_eq!(
        credential
            .invalidation_reason
            .as_ref()
            .and_then(|reason| reason.as_known()),
        Some(ConnectionHealthReason::RefreshOutcomeLost)
    );
    assert!(
        credential
            .open_cleanup_debt
            .iter()
            .any(|kind| kind.as_known() == Some(CleanupObligationKind::ProviderRevokeResidual))
    );

    let events = history_events(&history).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event.r#type == CredentialRefreshDispatched::FULL_NAME)
            .count(),
        1,
        "recovery must not redispatch"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event.r#type == CredentialRefreshOutcomeUnknown::FULL_NAME)
            .count(),
        1,
        "the expired sender must be fenced before the exact unknown outcome"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event.r#type == CredentialInvalidated::FULL_NAME)
            .count(),
        1
    );
    assert!(
        !events
            .iter()
            .any(|event| event.event.r#type == CredentialRefreshCommitted::FULL_NAME)
    );
    assert_eq!(provider_http.requests(), 0, "recovery must not call the provider");

    let settlement = recovery
        .refresh(refresh_request())
        .await
        .expect("refresh after recovery");
    assert!(matches!(
        settlement,
        RefreshSettlement::NotDispatched {
            reason: PreDispatchRefusal::ReconnectRequired,
        }
    ));
    assert_eq!(
        provider_http.requests(),
        0,
        "a refresh retry after recovery must not redispatch"
    );

    let event_count = events.len();
    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("retry"),
        RecoveryOutcome::ReconnectRequired
    );
    for (operation, fence) in [("different-refresh", 2), ("refresh-1", 3)] {
        assert_eq!(
            recovery
                .recover(recovery_request(operation, fence), granted())
                .await
                .expect("query another dispatch"),
            RecoveryOutcome::NotUnsettled
        );
    }
    assert_eq!(history_events(&history).await.len(), event_count);

    for reason in [
        ConnectionHealthReason::CustodyKeyLost,
        ConnectionHealthReason::RefreshOutcomeLost,
    ] {
        let independent_invalidation = InvalidateCredentialCommand {
            stream_id: credential_history_stream_id(&parent(), &secret_ref()).expect("stream id"),
            command: InvalidateCredential {
                secret_ref: MessageField::some(secret_ref()),
                reason: reason.into(),
                resource_parent: MessageField::some(parent()),
            },
        };
        CommandExecution::new(history.inner(), &independent_invalidation)
            .execute()
            .await
            .expect("record independent invalidation");
    }
    assert_eq!(
        recovery
            .recover(recovery_request("refresh-1", 2), granted())
            .await
            .expect("query an independent invalidation"),
        RecoveryOutcome::NotUnsettled
    );
    assert_eq!(provider_http.requests(), 0);
}

#[cfg(feature = "connector-authority")]
#[tokio::test]
async fn native_recovery_resolves_the_pinned_custody_link_before_using_openbao() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let history = open_history(&server).await;
    let stores = BrokerStores::open(js.clone(), BrokerStoreConfig::default())
        .await
        .unwrap();
    let owners = LiveTokenSetOwnerRegistry::new(KvLiveTokenSetOwnerStore::new(
        js.create_key_value(kv::Config {
            bucket: "NATIVE_TEST_TOKEN_OWNERS".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap(),
    ));
    owners
        .reserve(LiveTokenSetOwnerReservation::new(tenant(), parent(), secret_ref(), store_ref(1)).unwrap())
        .await
        .unwrap();
    let openbao = OpenBaoFixture::start().await;
    let envelope = test_envelope();
    let initial = seal(&envelope, 1, "initial", 1, &["read"]).await;
    openbao.provision(&store_ref(1), &initial).await;
    promote(&history).await;

    let acquisition = AcquisitionRef {
        tenant_id: MessageField::some(tenant()),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: "execution-project".to_owned(),
            }),
        }),
        acquisition_id: MessageField::some(AcquisitionId { sha256: vec![7; 32] }),
    };
    let acquisition_stream = acquisition_stream_id(&acquisition).unwrap();
    let grant = ConnectionGrantRef {
        resource_parent: acquisition.resource_parent.clone(),
        ..Default::default()
    };
    CommandExecution::new(
        &stores.acquisition,
        &AcceptAcquisition {
            stream_id: acquisition_stream.clone(),
            acquisition_ref: acquisition.clone(),
            acceptance: AcquisitionEvidence {
                r#use: MessageField::some(ConnectorCredentialUse {
                    binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                        ProxyBindingRef {
                            grant_ref: MessageField::some(grant.clone()),
                            ..Default::default()
                        },
                    ))),
                }),
                granted_use: MessageField::some(GrantedUse {
                    grant_ref: MessageField::some(grant),
                    ..Default::default()
                }),
                connection_ref: MessageField::some(ConnectionRef {
                    resource_parent: MessageField::some(project()),
                    connection_id: MessageField::some(connection_id()),
                    ..Default::default()
                }),
                invocation_id: MessageField::some(Default::default()),
                correlation_id: MessageField::some(correlation()),
                request_digest: MessageField::some(Default::default()),
                purpose: MessageField::some(AcquisitionPurpose {
                    purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
                }),
                deadline: MessageField::some(buffa_types::google::protobuf::Timestamp {
                    seconds: (NOW + 60) as i64,
                    ..Default::default()
                }),
                ..Default::default()
            },
        },
    )
    .execute()
    .await
    .unwrap();
    let custody_id = CredentialOperationId {
        value: "native-custody".to_owned(),
    };
    CommandExecution::new(
        &stores.acquisition,
        &RecordDispatch {
            stream_id: acquisition_stream,
            acquisition_ref: acquisition.clone(),
            credential_operation_id: custody_id.clone(),
        },
    )
    .execute()
    .await
    .unwrap();
    let operation = CustodyOperationRef {
        acquisition_ref: MessageField::some(acquisition),
        credential_operation_id: MessageField::some(custody_id),
    };
    CommandExecution::new(
        &stores.custody,
        &ClaimCustodyOperation {
            stream_id: custody_stream_id(&operation).unwrap(),
            operation: operation.clone(),
            correlation_id: correlation(),
        },
    )
    .execute()
    .await
    .unwrap();
    let link = CredentialRefreshRef {
        resource_parent: MessageField::some(project()),
        secret_ref: MessageField::some(secret_ref()),
        refresh_operation_id: MessageField::some(CredentialOperationId {
            value: "native-recovery".to_owned(),
        }),
        recovery_inputs: MessageField::some(CredentialRefreshRecoveryInputs {
            original_store_version: 1,
            expected_bundle_generation: 1,
            fence: 2,
            requested_scope: MessageField::some(RefreshRequestedScope {
                scopes: granted().scopes,
            }),
            granted_authority: MessageField::some(granted()),
        }),
    };
    CustodyRefreshLink::new(stores.custody.clone())
        .link(&operation, link.clone())
        .await
        .unwrap();
    let correlated = CorrelatedOpenBao::new(openbao.store.clone());
    let make_recovery = || {
        NativeOAuthRecovery::new(
            stores.clone(),
            ScopedCustodyCredentialHistory::new(history.inner().clone()),
            owners.clone(),
            correlated.clone(),
            test_envelope(),
        )
    };
    let recovery = make_recovery();
    let before_send = UNIX_EPOCH + Duration::from_secs(NOW);
    let unlinked = CredentialRefreshRef {
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: "different-custody".to_owned(),
            }),
        }),
        ..link.clone()
    };
    assert_eq!(
        recovery
            .recover_exact(&operation, &unlinked, before_send)
            .await
            .unwrap(),
        NativeOAuthRecoveryProgress::Ignored
    );
    assert_eq!(
        recovery.recover_exact(&operation, &link, before_send).await.unwrap(),
        NativeOAuthRecoveryProgress::Pending
    );
    assert!(correlated.correlations.lock().unwrap().is_empty());
    dispatch(&history, "native-recovery", 2).await;
    write_successor(&openbao.store, &envelope, "native-recovery", 2, &["read"]).await;
    let worker = make_recovery().open_worker().await.unwrap();
    let shutdown = CancellationToken::new();
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::try_join!(Box::pin(worker.run(shutdown.clone())), async {
            while !history
                .load(&secret_ref())
                .await
                .unwrap()
                .present()
                .is_some_and(|state| {
                    state.current_version.version == 2 && state.unsettled_refresh.as_option().is_none()
                })
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            shutdown.cancel();
            Ok(())
        },)
    })
    .await
    .expect("recovery worker settles the JetStream delivery")
    .expect("recovery worker stops after settlement");
    let after_expiry = UNIX_EPOCH + Duration::from_secs(NOW + 61);
    let committed = NativeOAuthRecoveryProgress::Settled(RecoveryOutcome::Committed { bundle_generation: 2 });
    assert_eq!(
        recovery.recover_exact(&operation, &link, after_expiry).await.unwrap(),
        committed
    );
    assert_eq!(
        correlated.correlations.lock().unwrap().as_slice(),
        [trogon_credential_domain::AuditCorrelationId::new(&correlation().value).unwrap()]
    );
    let events = history_events(&history).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event.r#type == CredentialRefreshDispatched::FULL_NAME)
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event.r#type == CredentialRefreshCommitted::FULL_NAME)
            .count(),
        1
    );
}
