#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Local Broker acceptance for a refresh-required stored OAuth acquisition.
//!
//! Drives the Broker over scoped NATS with real JetStream histories and a separate
//! restore authority, OpenBao KV v2, OpenBao Transit, and a loopback OAuth server.
//! Admission supplies fixture grant facts and reads the protected executor registration.

use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_nats::{Client, ConnectOptions, HeaderMap, RequestErrorKind};
use async_trait::async_trait;
use axum::{Form, Json, Router, extract::State, http::StatusCode, routing::post};
use buffa::{Message as _, MessageField, MessageName as _};
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::{ContentType, constants::HEADER_CONTENT_TYPE, status_codec::decode_reply};
use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use tokio::{net::TcpListener, task::JoinSet};
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::{CredentialOwnerId, CredentialVersion};
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::{CommandExecution, ReadFrom, ReadStreamRequest, StreamRead};
use trogon_key_management::{
    KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyOperationError, KeyPurpose,
    KeyRef, KeyState, TenantId,
};
use trogon_key_management_openbao::{OpenBaoTransit, no_redirect_client};
use trogon_nats::test_support::{CoreTestServer, JetStreamTestServer};
use trogon_secret_store::{
    OpenBaoSecretStore, OpenBaoTransport, SecretMaterial, SecretStoreCasError, SecretStoreTokenSetCompareAndSet,
    SecretStoreTokenSetGet, TokenSetId, TokenSetLocator, TokenSetRef, TokenSetStoreError,
};
use trogon_secrets_service::broker::admission::AdmissionError;
use trogon_secrets_service::broker::custody_admission::ScopedCustodyCredentialHistory;
use trogon_secrets_service::broker::executor_authority::{
    AuthoritativeExecutorRegistration, ExecutorProjectScope, ExecutorRegistrationAuthority,
    jetstream::{JetStreamExecutorRegistrationOwner, executor_registration_stream_config},
};
use trogon_secrets_service::broker::ports::{
    AdmissionContext, AdmissionLease, AdmittedAcquisition, BrokerAdmission, CustodyAdmission, CustodyAdmissionGrant,
    CustodyCallContext, CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest, TenantDirectory,
};
use trogon_secrets_service::broker::store::{
    BrokerStoreConfig, BrokerStores, RESTORE_FENCE_BUCKET, RestoreFence, acquisition_stream_id,
};
use trogon_secrets_service::broker::{BrokerRuntime, CommittedCustody, CustodyRuntime};
use trogon_secrets_service::broker_credential_history::{
    CredentialHistoryStore, CredentialHistoryStoreConfig, CredentialHistorySubjects, PromoteTokenSet,
    credential_history_stream_id,
};
use trogon_secrets_service::broker_material::{
    AdmittedOAuthMaterial, BindingError, CredentialBindingSource, CustodyRefreshDispatch, KvLiveTokenSetOwnerStore,
    LiveTokenSetOwnerRegistry, LiveTokenSetOwnerReservation, LiveTokenSetOwnerResolver, NkeysReplySealer,
    RecipientKeySource, RefreshProfile, RefreshProfileError, RefreshProfileSource, RefreshTokenOmission,
    SelectedCredential, StoreTokenSetCandidate, StoredOAuthMaterial, TenantBoundSecretVersion, TokenSetPlaintext,
    TokenSetSealBinding, TokenSetSealer, ValidityPolicy,
};
use trogon_secrets_service::broker_token_envelope::{
    KsmTokenSetEnvelope, TokenSetKeySelectionError, TokenSetKeySeries, TokenSetKeySeriesSource,
};
use trogon_secrets_service::provider_grants::{
    ClientAuthentication, OAuthResponseSpec, ProviderGrantEffects, ProviderHttp, ProviderHttpError,
    ProviderHttpRequest, ProviderHttpResponse, ProviderRequestBody, ScopeNormalization, ScopeSeparator, TokenEndpoint,
};
use trogon_secrets_service::{AdmissionLimit, RequesterXkey, TenantAccount, broker_nats};
use trogon_std::SecretString;
use trogon_std::time::FixedEpochClock;
use trogonai_proto::connections::audit::v1alpha1::GrantedUse;
use trogonai_proto::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, ConnectionRef,
    CredentialBinding, CredentialOperationId, CredentialResourceParent, CredentialRoleName, GrantedAuthority,
    InvocationId, PrincipalId, ProjectResourceParent, ProviderAppId, ProviderAppParent, ProviderAppRef, ProviderScope,
    ScopeEvidence, StagePromotionBinding, StagePromotionProtection, access_expiry::Evidence,
    credential_resource_parent, provider_app_parent,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::broker::custody::v1alpha1::{CustodyOperationEvent, custody_operation_event};
use trogonai_proto::secrets::broker::v1alpha1::{
    AcquireCredentialRequest, AcquireCredentialResponse, AcquisitionAcceptance, AcquisitionMethod, AcquisitionPurpose,
    AcquisitionRecipient, AcquisitionReplyReserved, ConnectorCredentialUse, CredentialReply,
    GetCredentialAcquisitionRequest, GetCredentialAcquisitionResponse, SealedCredentialReply, StoredOAuthGrant,
    acquire_credential_response, acquisition_method, acquisition_purpose, acquisition_status, connector_credential_use,
    credential_reply, get_credential_acquisition_response,
};
use trogonai_proto::secrets::credentials::v1alpha1::{CredentialPurpose, PromoteTokenBundle, TokenBundle};
use trogonai_proto::secrets::v1alpha1::{SecretRef, SecretVersionRef};

#[path = "support/openbao.rs"]
mod openbao_fixture;
use openbao_fixture::{OpenBaoFixture, provision_transit, scoped_token};

const SERVICE: &str = "connection-relay";
const GRANT: &str = "grant-1";
const BINDING: &str = "binding-1";
const PROJECT: &str = "execution";
const CORRELATION: &str = "correlation-1";

type History = CredentialHistoryStore<JetStreamStore<CredentialHistorySubjects>>;

fn secret_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn staged_ref() -> SecretRef {
    SecretRef { id: "b".repeat(43) }
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: PROJECT.to_owned(),
        }),
    }
}

fn parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project()))),
    }
}

fn tenant_node() -> NodeId {
    NodeId {
        value: "tenant-node".to_owned(),
    }
}

fn grant_ref() -> trogonai_proto::connections::types::v1alpha1::ConnectionGrantRef {
    trogonai_proto::connections::types::v1alpha1::ConnectionGrantRef {
        grant_id: MessageField::some(trogonai_proto::connections::types::v1alpha1::ConnectionGrantId {
            value: GRANT.to_owned(),
        }),
        resource_parent: MessageField::some(project()),
    }
}

fn token_set_ref(version: u64) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new(PROJECT).unwrap(),
            TokenSetId::new(secret_ref().id).unwrap(),
        ),
        CredentialVersion::new(version).unwrap(),
    )
}

fn acquire_request(invocation: &str) -> AcquireCredentialRequest {
    AcquireCredentialRequest {
        r#use: MessageField::some(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                trogonai_proto::connections::types::v1alpha1::ProxyBindingRef {
                    grant_ref: MessageField::some(grant_ref()),
                    binding_id: MessageField::some(trogonai_proto::connections::types::v1alpha1::ProxyBindingId {
                        value: BINDING.to_owned(),
                    }),
                },
            ))),
        }),
        invocation_id: MessageField::some(InvocationId {
            value: invocation.to_owned(),
        }),
        correlation_id: MessageField::some(AuditCorrelationId {
            value: CORRELATION.to_owned(),
        }),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
    }
}

struct FixtureKeySeries(KeyRef);

impl TokenSetKeySeriesSource for FixtureKeySeries {
    async fn select(
        &self,
        binding: &TokenSetSealBinding,
        generation: Option<NonZeroU32>,
        _id: &AuditCorrelationId,
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        TokenSetKeySeries::new(
            &binding.tenant_id,
            generation.map_or(1, NonZeroU32::get),
            self.0.clone(),
        )
    }
}

struct FixtureKeyAdmission(Arc<AtomicBool>);

impl KeyAdmissionView for FixtureKeyAdmission {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        let admission = if self.0.load(Ordering::SeqCst) {
            KeyAdmission::Paused
        } else {
            KeyAdmission::Enabled
        };
        Ok(KeyBinding::new(
            key.clone(),
            TenantId::new(tenant_node().value).expect("test tenant"),
            KeyPurpose::new("sealing").expect("test key purpose"),
            KeyState::Active,
            admission,
            KeyBackendLifecycle::Active,
            vec![KeyCapability::EnvelopeWrapping],
        ))
    }
}

#[derive(Clone)]
struct VersionedTokenStore {
    inner: OpenBaoSecretStore,
    history: History,
    secret_ref: SecretRef,
}

impl SecretStoreTokenSetGet for VersionedTokenStore {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        correlation_id: &trogon_credential_domain::AuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        if token_set.version().get() >= 2 {
            let snapshot =
                self.history
                    .load(&self.secret_ref)
                    .await
                    .map_err(|error| TokenSetStoreError::BackendUnavailable {
                        message: error.to_string(),
                    })?;
            let credential = snapshot.present().ok_or_else(|| TokenSetStoreError::VersionMissing {
                token_set: token_set.clone(),
            })?;
            assert_eq!(credential.bundle_generation, Some(2));
            assert_eq!(
                credential.current_version.as_option().map(|version| version.version),
                Some(2)
            );
            assert!(credential.unsettled_refresh.as_option().is_none());
        }
        self.inner.get_token_set(token_set, correlation_id).await
    }
}

impl SecretStoreTokenSetCompareAndSet for VersionedTokenStore {
    async fn compare_and_set_token_set(
        &self,
        expected: &TokenSetRef,
        value: SecretString,
        correlation_id: &trogon_credential_domain::AuditCorrelationId,
    ) -> Result<TokenSetRef, SecretStoreCasError> {
        let snapshot = self
            .history
            .load(&self.secret_ref)
            .await
            .map_err(|_| SecretStoreCasError::Unavailable)?;
        let credential = snapshot.present().ok_or(SecretStoreCasError::Unavailable)?;
        assert!(
            credential.unsettled_refresh.as_option().is_some(),
            "the write-ahead refresh dispatch must be durable before rotation"
        );
        self.inner
            .compare_and_set_token_set(expected, value, correlation_id)
            .await
    }
}

type OwnerResolver = LiveTokenSetOwnerResolver<
    KvLiveTokenSetOwnerStore,
    ScopedCustodyCredentialHistory<JetStreamStore<CredentialHistorySubjects>>,
>;

#[derive(Clone)]
struct FixtureBindings {
    secret_ref: SecretRef,
    tenant: NodeId,
    history: History,
    owner_resolver: OwnerResolver,
}

impl CredentialBindingSource for FixtureBindings {
    async fn select(&self, _request: &CustodyMaterialRequest) -> Result<SelectedCredential, BindingError> {
        let snapshot = self
            .history
            .load(&self.secret_ref)
            .await
            .map_err(|_| BindingError::Unavailable)?;
        let credential = snapshot.present().ok_or(BindingError::Denied)?;
        let bundle_generation = credential.bundle_generation.ok_or(BindingError::Denied)?;
        let store_ref = self
            .owner_resolver
            .resolve(&TenantBoundSecretVersion {
                tenant_id: self.tenant.clone(),
                resource_parent: credential
                    .resource_parent
                    .as_option()
                    .cloned()
                    .ok_or(BindingError::Denied)?,
                secret_version: credential
                    .current_version
                    .as_option()
                    .cloned()
                    .ok_or(BindingError::Denied)?,
            })
            .await
            .map_err(|_| BindingError::Unavailable)?;
        Ok(SelectedCredential {
            secret_ref: self.secret_ref.clone(),
            store_ref,
            binding: CredentialBinding {
                role: MessageField::some(CredentialRoleName {
                    value: "oauth".to_owned(),
                }),
                secret_ref: MessageField::some(self.secret_ref.clone()),
                binding_generation: 1,
                borrowed: false,
            },
            lifecycle: credential.lifecycle.as_known().ok_or(BindingError::Denied)?,
            bundle_generation,
            last_fence: credential.last_fence.ok_or(BindingError::Denied)?,
            unsettled_refresh: credential.unsettled_refresh.is_set(),
            seal_binding: TokenSetSealBinding {
                tenant_id: self.tenant.clone(),
                secret_ref: self.secret_ref.clone(),
                purpose: CredentialPurpose::Live,
                bundle_generation,
            },
        })
    }
}

#[derive(Clone)]
struct FixtureProfiles;

impl RefreshProfileSource for FixtureProfiles {
    async fn profile(
        &self,
        _request: &CustodyMaterialRequest,
        selected: &SelectedCredential,
    ) -> Result<RefreshProfile, RefreshProfileError> {
        Ok(RefreshProfile {
            operation_id: CredentialOperationId {
                value: "refresh-op-1".to_owned(),
            },
            fence: selected.last_fence.saturating_add(1),
            token_endpoint: TokenEndpoint::parse("https://provider.example.invalid/token").unwrap(),
            client_authentication: ClientAuthentication::None { client_id: None },
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: OAuthResponseSpec::rfc6749(ScopeNormalization::Exact, ScopeSeparator::Space),
            refresh_token_omission: RefreshTokenOmission::Consumed,
            granted_authority: GrantedAuthority {
                scopes: vec![ProviderScope {
                    value: "read".to_owned(),
                }],
                resource_refs: Vec::new(),
                evidence: ScopeEvidence::ProviderReported.into(),
            },
            issuer: "https://issuer.example".to_owned(),
            store_ref: selected.store_ref.clone(),
            seal_binding: selected.seal_binding.clone(),
        })
    }
}

#[derive(Clone)]
struct FixtureProvider {
    endpoint: url::Url,
    http: reqwest::Client,
    history: History,
    secret_ref: SecretRef,
}

#[async_trait]
impl ProviderHttp for FixtureProvider {
    async fn post(&self, request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        let snapshot = self.history.load(&self.secret_ref).await.unwrap();
        let credential = snapshot.present().expect("credential history");
        let unsettled = credential
            .unsettled_refresh
            .as_option()
            .expect("the write-ahead refresh dispatch must be durable before the provider effect");
        assert_eq!(
            unsettled
                .operation_id
                .as_option()
                .map(|operation| operation.value.as_str()),
            Some("refresh-op-1")
        );
        assert_eq!(unsettled.expected_bundle_generation, 1);
        assert!(!unsettled.outcome_unknown);
        let ProviderRequestBody::Form(fields) = request.body else {
            panic!("refresh must use a form request");
        };
        let response = self
            .http
            .post(self.endpoint.clone())
            .form(&fields)
            .timeout(request.timeout)
            .send()
            .await
            .map_err(|_| ProviderHttpError::NoResponse)?;
        let status = response.status().as_u16();
        let body = response
            .bytes()
            .await
            .map_err(|_| ProviderHttpError::NoResponse)?
            .to_vec();
        Ok(ProviderHttpResponse {
            status,
            retry_after: None,
            body,
        })
    }
}

#[derive(serde::Deserialize)]
struct RefreshForm {
    grant_type: String,
    refresh_token: String,
}

async fn provider_refresh(
    State(calls): State<Arc<AtomicUsize>>,
    Form(form): Form<RefreshForm>,
) -> (StatusCode, Json<serde_json::Value>) {
    if form.grant_type != "refresh_token"
        || form.refresh_token != "refresh-1"
        || calls.fetch_add(1, Ordering::SeqCst) != 0
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid_grant"})),
        );
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "access_token": "new-access",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "new-refresh",
            "scope": "read",
        })),
    )
}

#[derive(Clone)]
struct FixtureKeyPolicy;

impl KeyPolicy for FixtureKeyPolicy {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        Ok(KeyPolicyDecision::Eligible)
    }
}

#[derive(Clone)]
struct FixtureTenants {
    account: TenantAccount,
    tenant: NodeId,
}

impl TenantDirectory for FixtureTenants {
    type Error = AdmissionError;

    async fn tenant_node(&self, tenant: &TenantAccount) -> Result<NodeId, Self::Error> {
        if tenant != &self.account {
            return Err(AdmissionError::Unavailable);
        }
        Ok(self.tenant.clone())
    }
}

struct FixtureLease;

impl AdmissionLease for FixtureLease {
    type Error = Infallible;

    fn require_live(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(60)
    }
}

#[derive(Clone)]
struct FixtureAdmission {
    recipient: AcquisitionRecipient,
    accepted: Arc<Mutex<Option<AcquisitionAcceptance>>>,
}

impl BrokerAdmission for FixtureAdmission {
    type Error = Infallible;
    type Lease = FixtureLease;

    async fn admit(
        &self,
        context: &AdmissionContext,
        request: &AcquireCredentialRequest,
    ) -> Result<AdmittedAcquisition<Self::Lease>, Self::Error> {
        let acceptance = AcquisitionAcceptance {
            r#use: request.r#use.clone(),
            granted_use: MessageField::some(GrantedUse {
                grant_ref: MessageField::some(grant_ref()),
                ..Default::default()
            }),
            delegated_use: Default::default(),
            workload_use: Default::default(),
            connection_ref: MessageField::some(ConnectionRef {
                connection_id: MessageField::some(ConnectionId {
                    value: "connection-1".to_owned(),
                }),
                resource_parent: MessageField::some(project()),
                ..Default::default()
            }),
            authorization_generation: 1,
            credential_role: MessageField::some(CredentialRoleName {
                value: "oauth".to_owned(),
            }),
            destination: MessageField::some(EgressHost {
                host: "provider.example.invalid".to_owned(),
                port: 443,
            }),
            method: MessageField::some(AcquisitionMethod {
                method: Some(acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
                    provider_app_ref: MessageField::some(ProviderAppRef {
                        provider_app_id: MessageField::some(ProviderAppId {
                            value: "app-1".to_owned(),
                        }),
                        resource_parent: MessageField::some(ProviderAppParent {
                            scope: Some(provider_app_parent::Scope::Project(Box::new(project()))),
                        }),
                    }),
                }))),
            }),
            recipient: MessageField::some(self.recipient.clone()),
            correlation_id: request.correlation_id.clone(),
            invocation_id: request.invocation_id.clone(),
            request_digest: MessageField::some(context.request_digest().cloned().expect("request digest")),
            deadline: MessageField::some(Timestamp {
                seconds: 4_000_000_000,
                nanos: 0,
                ..Default::default()
            }),
            purpose: request.purpose.clone(),
            permit_ref: Default::default(),
            egress_policy_ref: Default::default(),
        };
        *self.accepted.lock().unwrap() = Some(acceptance.clone());
        Ok(AdmittedAcquisition {
            acceptance,
            lease: FixtureLease,
        })
    }

    async fn authorize_status(&self, _context: &AdmissionContext) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn reauthorize(
        &self,
        _context: &AdmissionContext,
        _lease: &Self::Lease,
        _acceptance: &AcquisitionAcceptance,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[derive(Clone)]
struct FixtureCustodyAdmission<R> {
    history: History,
    secret_ref: SecretRef,
    accepted: Arc<Mutex<Option<AcquisitionAcceptance>>>,
    recipients: R,
}

impl<R: RecipientKeySource> CustodyAdmission for FixtureCustodyAdmission<R> {
    type Error = AdmissionError;

    async fn authorize(&self, context: &CustodyCallContext) -> Result<CustodyAdmissionGrant, Self::Error> {
        let acceptance = self.accepted.lock().unwrap().clone().expect("admission");
        let acquisition = context
            .operation
            .acquisition_ref
            .as_option()
            .expect("committed acquisition");
        let recipient = acceptance.recipient.as_option().expect("accepted recipient");
        self.recipients
            .resolve_recipient(acquisition, recipient)
            .await
            .map_err(|_| Self::Error::Denied("executor registration"))?;
        let snapshot = self.history.load(&self.secret_ref).await.unwrap();
        let credential = snapshot.present().expect("credential history");
        Ok(CustodyAdmissionGrant {
            acceptance,
            credential_generation: credential.bundle_generation.expect("bundle generation"),
        })
    }
}

async fn broker_request<R, S>(executor: &Client, subject: &str, request: &R) -> S
where
    R: buffa::Message,
    S: buffa::Message + serde::de::DeserializeOwned,
{
    let response = tokio::time::timeout(Duration::from_secs(6), async {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_CONTENT_TYPE, ContentType::Protobuf.header_value());
        let payload = bytes::Bytes::from(request.encode_to_vec());
        loop {
            match executor
                .request_with_headers(subject.to_owned(), headers.clone(), payload.clone())
                .await
            {
                Ok(response) => break response,
                Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(error) => panic!("Broker request failed: {error}"),
            }
        }
    })
    .await
    .expect("Broker reply deadline");
    decode_reply(response.headers.as_ref(), &response.payload, ContentType::Protobuf).expect("decode Broker reply")
}

async fn acquire_over_nats(
    executor: &Client,
    subject: &str,
    request: &AcquireCredentialRequest,
) -> acquire_credential_response::Result {
    let reply: AcquireCredentialResponse = broker_request(executor, subject, request).await;
    reply.result.expect("acquisition result")
}

async fn promote(history: &History) {
    let secret_ref = secret_ref();
    let parent = parent();
    let connection_id = ConnectionId {
        value: "connection-1".to_owned(),
    };
    let attempt_ref = AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: "attempt-1".to_owned(),
        }),
        resource_parent: MessageField::some(project()),
    };
    let staged_ref = staged_ref();
    let bundle = TokenBundle {
        secret_version_ref: MessageField::some(SecretVersionRef {
            secret: MessageField::some(secret_ref.clone()),
            version: 1,
        }),
        refresh_token_expires_at: MessageField::default(),
        granted_authority: MessageField::some(GrantedAuthority {
            scopes: vec![ProviderScope {
                value: "read".to_owned(),
            }],
            resource_refs: Vec::new(),
            evidence: ScopeEvidence::ProviderReported.into(),
        }),
        access_expiry: MessageField::some(AccessExpiry {
            evidence: Some(Evidence::Unknown(Box::default())),
        }),
    };
    let command = PromoteTokenSet {
        stream_id: credential_history_stream_id(&parent, &secret_ref).unwrap(),
        command: PromoteTokenBundle {
            secret_ref: MessageField::some(secret_ref),
            connection_id: MessageField::some(connection_id.clone()),
            attempt_ref: MessageField::some(attempt_ref.clone()),
            staged_secret_ref: MessageField::some(staged_ref.clone()),
            bundle_generation: 1,
            bundle: MessageField::some(bundle),
            resource_parent: MessageField::some(parent),
            promotion_protection: MessageField::some(StagePromotionProtection {
                binding: MessageField::some(StagePromotionBinding {
                    attempt_ref: MessageField::some(attempt_ref),
                    staged_bundle_ref: MessageField::some(SecretVersionRef {
                        secret: MessageField::some(staged_ref),
                        version: 1,
                    }),
                    connection_id: MessageField::some(connection_id),
                    authorization_generation: 1,
                }),
                stage_stream_revision: 1,
            }),
        },
    };
    CommandExecution::new(history.inner(), &command)
        .execute()
        .await
        .expect("promote token set");
}

fn opened_reply(sealed: &SealedCredentialReply, recipient: &XKey, sender: &XKey) -> CredentialReply {
    let plaintext = recipient
        .open(&sealed.xkey_sealed_reply, sender)
        .expect("open sealed credential");
    CredentialReply::decode_from_slice(&plaintext).expect("decode credential reply")
}

async fn event_receipts(store: &impl StreamRead<str>, stream_id: &str, stream: &str) -> Vec<serde_json::Value> {
    store
        .read_stream(ReadStreamRequest {
            stream_id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap_or_else(|_| panic!("could not read {stream}"))
        .events
        .into_iter()
        .map(|entry| {
            let event_type = entry.event.r#type;
            let action = if event_type == CustodyOperationEvent::FULL_NAME {
                let envelope = CustodyOperationEvent::decode_from_slice(&entry.event.content).expect("custody event");
                match envelope.event.expect("custody event variant") {
                    custody_operation_event::Event::Claimed(_) => "Claimed",
                    custody_operation_event::Event::RefreshLinked(_) => "RefreshLinked",
                    custody_operation_event::Event::ConsumptiveExchangeReserved(_) => "ConsumptiveExchangeReserved",
                    custody_operation_event::Event::OutcomeUnknown(_) => "OutcomeUnknown",
                    custody_operation_event::Event::Succeeded(_) => "Succeeded",
                    custody_operation_event::Event::Failed(_) => "Failed",
                }
            } else {
                event_type.rsplit('.').next().expect("event name")
            };
            serde_json::json!({
                "stream": stream,
                "position": entry.stream_position.to_string(),
                "recorded_at": entry.recorded_at.to_rfc3339(),
                "event_type": event_type,
                "action": action,
            })
        })
        .collect()
}

#[tokio::test]
async fn refresh_required_oauth_acquisition_commits_one_successor_and_retry_does_not_refresh_again() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time")
        .as_secs();
    let tenant_account = KeyPair::new_account().public_key();
    let executor_xkey = XKey::new();
    let service_xkey = XKey::new();
    let reply_sealer =
        NkeysReplySealer::from_seed(&SecretString::new(service_xkey.seed().expect("service seed")).unwrap()).unwrap();
    let broker_key = KeyPair::new_user();
    let executor_key = KeyPair::new_user();
    let prefix = format!("{tenant_account}.secrets-broker.v1.service.{SERVICE}.CredentialBrokerService");
    let acquire_subject = format!("{prefix}.AcquireCredential");
    let get_subject = format!("{prefix}.GetCredentialAcquisition");
    let inbox = format!("_INBOX.{tenant_account}.service.{SERVICE}");
    let configuration = format!(
        r#"
        jetstream {{ store_dir: "/tmp/broker-oauth-acceptance" }}
        authorization {{
            users: [
                {{ nkey: "{}" }},
                {{ nkey: "{}", permissions: {{
                    publish: ["{acquire_subject}", "{get_subject}"],
                    subscribe: ["{inbox}.>"]
                }} }}
            ]
        }}
        "#,
        broker_key.public_key(),
        executor_key.public_key()
    );
    let nats = CoreTestServer::start_with_config(&configuration).await;
    let broker_client = ConnectOptions::new()
        .nkey(broker_key.seed().expect("Broker test identity"))
        .connect(nats.address())
        .await
        .expect("connect Broker");
    let executor = ConnectOptions::new()
        .nkey(executor_key.seed().expect("executor test identity"))
        .custom_inbox_prefix(inbox)
        .connect(nats.address())
        .await
        .expect("connect executor");
    let jetstream = async_nats::jetstream::new(broker_client.clone());
    let restore_server = JetStreamTestServer::start().await;
    let restore_js = restore_server.jetstream().await;
    let restore_bucket = restore_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .expect("independent restore bucket");
    let restore_epoch = RestoreFence::new(restore_bucket)
        .advance()
        .await
        .expect("initialize restore fence");
    let restore_fence = RestoreFence::open(&restore_js)
        .await
        .expect("open independent restore fence");
    let stores = BrokerStores::open(jetstream.clone(), BrokerStoreConfig::default())
        .await
        .expect("broker stores");
    let executor_history = "BROKER_TEST_EXECUTORS";
    let executor_snapshots = "BROKER_TEST_EXECUTOR_SNAPSHOTS";
    jetstream
        .create_stream(executor_registration_stream_config(executor_history))
        .await
        .expect("provision executor history");
    jetstream
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: executor_snapshots.to_owned(),
            ..Default::default()
        })
        .await
        .expect("provision executor snapshots");
    let executor_owner = JetStreamExecutorRegistrationOwner::open(
        &jetstream,
        executor_history,
        executor_snapshots,
        restore_fence.clone(),
    )
    .await
    .expect("open protected executor owner");
    let tenants = FixtureTenants {
        account: TenantAccount::parse(&tenant_account).expect("tenant account"),
        tenant: tenant_node(),
    };
    let issued_at = SystemTime::now();
    let registration = AuthoritativeExecutorRegistration {
        tenant_id: tenant_node(),
        tenant_account: tenants.account.clone(),
        principal_id: PrincipalId {
            value: SERVICE.to_owned(),
        },
        registration_revision: 1,
        recovery_fence: restore_epoch,
        reply_xkey: RequesterXkey::parse(&executor_xkey.public_key()).expect("executor key"),
        project_scope: ExecutorProjectScope::Only(vec![ProjectId {
            value: PROJECT.to_owned(),
        }]),
        issued_at,
        expires_at: issued_at + Duration::from_secs(300),
    };
    executor_owner
        .issue(0, registration.clone())
        .await
        .expect("issue executor registration");
    let recipients = ExecutorRegistrationAuthority::new(executor_owner.clone(), tenants.clone());
    let secret_ref = secret_ref();
    let history = CredentialHistoryStore::open(jetstream.clone(), CredentialHistoryStoreConfig::new(parent()))
        .await
        .expect("credential history");
    let owner_bucket = "BROKER_TEST_TOKEN_SET_OWNERS";
    jetstream
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: owner_bucket.to_owned(),
            ..Default::default()
        })
        .await
        .expect("provision owner bucket");
    let owners = LiveTokenSetOwnerRegistry::open(&jetstream, owner_bucket)
        .await
        .expect("protected owner registry");
    owners
        .reserve(
            LiveTokenSetOwnerReservation::new(tenant_node(), parent(), secret_ref.clone(), token_set_ref(1))
                .expect("ownership assignment"),
        )
        .await
        .expect("reserve token-set owner");
    let owner_resolver = owners.resolver(&history);
    let openbao = OpenBaoFixture::start().await;
    let http = no_redirect_client().expect("OpenBao client");
    provision_transit(&http, &openbao.address).await;
    let transit_token = scoped_token(
        &http,
        &openbao.address,
        "broker-test-transit",
        r#"
        path "token-set-test/config/keys" { capabilities = ["read"] }
        path "token-set-test/encrypt/sealing" { capabilities = ["update"] }
        path "token-set-test/decrypt/sealing" { capabilities = ["update"] }
    "#,
    )
    .await;
    let store_token = scoped_token(
        &http,
        &openbao.address,
        "broker-test-store",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../devops/openbao/policies/token-set-runtime.hcl"
        )),
    )
    .await;
    let key_ref = KeyRef::new("token-set-key").expect("test key");
    let key_paused = Arc::new(AtomicBool::new(false));
    let envelope = || {
        let mut transit = OpenBaoTransit::with_http(
            http.clone(),
            url::Url::parse(&openbao.address).expect("endpoint"),
            transit_token.clone(),
            Duration::from_secs(5),
            FixtureKeyAdmission(Arc::clone(&key_paused)),
        )
        .expect("build Transit adapter");
        transit
            .bind_key(key_ref.clone(), "token-set-test".to_owned(), "sealing".to_owned())
            .expect("bind key");
        KsmTokenSetEnvelope::new(FixtureKeySeries(key_ref.clone()), transit)
    };
    let original = TokenSetPlaintext {
        access_token: SecretString::new("expired-access").expect("fixture token"),
        refresh_token: Some(SecretString::new("refresh-1").expect("fixture refresh token")),
        token_type: "Bearer".to_owned(),
        access_expiry: AccessExpiry {
            evidence: Some(Evidence::ReportedExpiresAt(Box::new(Timestamp {
                seconds: (now - 100) as i64,
                ..Default::default()
            }))),
        },
        refresh_token_expires_at: None,
        granted_scope: Some(vec!["read".to_owned()]),
        issuer: "https://issuer.example".to_owned(),
        resource: None,
        bundle_generation: 1,
        operation_id: "initial-op".to_owned(),
        fence: 1,
    };
    let sealed = envelope()
        .seal(
            &original,
            &TokenSetSealBinding {
                tenant_id: tenant_node(),
                secret_ref: secret_ref.clone(),
                purpose: CredentialPurpose::Live,
                bundle_generation: 1,
            },
            &AuditCorrelationId {
                value: CORRELATION.to_owned(),
            },
        )
        .await
        .expect("seal initial grant with Transit");
    openbao.provision(&token_set_ref(1), &sealed).await;
    promote(&history).await;
    let token_store = VersionedTokenStore {
        inner: OpenBaoSecretStore::new(
            &openbao.address,
            store_token.as_str(),
            OpenBaoTransport::PlaintextAllowed,
        )
        .expect("scoped OpenBao KV store"),
        history: history.clone(),
        secret_ref: secret_ref.clone(),
    };

    let provider_calls = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind provider fixture");
    let provider_address = listener.local_addr().expect("provider fixture address");
    let router = Router::new()
        .route("/token", post(provider_refresh))
        .with_state(Arc::clone(&provider_calls));
    let mut provider_task = JoinSet::new();
    provider_task.spawn(async move { axum::serve(listener, router).await.expect("serve provider fixture") });
    let provider = FixtureProvider {
        endpoint: url::Url::parse(&format!("http://{provider_address}/token")).expect("provider fixture endpoint"),
        http: http.clone(),
        history: history.clone(),
        secret_ref: secret_ref.clone(),
    };
    let bindings = FixtureBindings {
        secret_ref: secret_ref.clone(),
        tenant: tenant_node(),
        history: history.clone(),
        owner_resolver,
    };
    let refresh = CustodyRefreshDispatch::new(
        bindings.clone(),
        token_store.clone(),
        FixtureKeyPolicy,
        envelope(),
        envelope(),
        history.clone(),
        trogon_secrets_service::broker_material::SecretStoreTokenSetRotation::new(token_store.clone()),
        FixtureProfiles,
        ProviderGrantEffects::new(provider, move || UNIX_EPOCH + Duration::from_secs(now)),
        FixedEpochClock::from_secs(now),
        StoreTokenSetCandidate::new(token_store.clone(), envelope()),
    )
    .with_operation_writer(stores.custody.clone());
    let material = AdmittedOAuthMaterial::new(
        StoredOAuthMaterial::new(
            bindings,
            token_store.clone(),
            FixtureKeyPolicy,
            envelope(),
            recipients.clone(),
            reply_sealer,
            FixedEpochClock::from_secs(now),
            ValidityPolicy::new(Duration::from_secs(3600), Duration::from_secs(30)),
        ),
        refresh,
    );

    let acquisition_store = stores.acquisition.clone();
    let accepted = Arc::new(Mutex::new(None));
    let custody = CustodyRuntime::new(
        stores.custody.clone(),
        FixtureCustodyAdmission {
            history: history.clone(),
            secret_ref: secret_ref.clone(),
            accepted: Arc::clone(&accepted),
            recipients,
        },
        material,
        FixtureKeyPolicy,
    );
    let custody = CommittedCustody::new(acquisition_store.clone(), custody);
    let runtime = BrokerRuntime::new(
        acquisition_store,
        FixtureAdmission {
            recipient: AcquisitionRecipient {
                principal_id: MessageField::some(registration.principal_id.clone()),
                registration_revision: registration.registration_revision,
                recovery_fence: registration.recovery_fence,
                reply_key_sha256: Sha256::digest(registration.reply_xkey.as_str().as_bytes()).to_vec(),
            },
            accepted: Arc::clone(&accepted),
        },
        custody,
        FixtureKeyPolicy,
        tenants,
        restore_fence,
    );
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(broker_nats::serve(
        broker_client,
        Arc::new(runtime),
        AdmissionLimit::default(),
        shutdown.clone(),
    ));

    let request = acquire_request("invocation-1");
    let acquire_credential_response::Result::Credential(sealed) =
        acquire_over_nats(&executor, &acquire_subject, &request).await
    else {
        panic!("first acquisition must return a sealed credential");
    };
    let reply = opened_reply(&sealed, &executor_xkey, &service_xkey);
    let get_request = GetCredentialAcquisitionRequest {
        acquisition_ref: reply.acquisition_ref.clone(),
    };
    let status_reply: GetCredentialAcquisitionResponse = broker_request(&executor, &get_subject, &get_request).await;
    let Some(get_credential_acquisition_response::Result::Status(status)) = status_reply.result else {
        panic!("GetCredentialAcquisition must return redacted status");
    };
    assert_eq!(status.acquisition_ref, reply.acquisition_ref);
    assert!(matches!(
        status.custody,
        Some(acquisition_status::Custody::Succeeded(_))
    ));
    assert_eq!(
        reply
            .access_metadata
            .as_option()
            .map(|metadata| metadata.credential_generation),
        Some(2)
    );
    match reply.credential {
        Some(credential_reply::Credential::AccessCredential(token)) => {
            assert!(token == b"new-access");
        }
        _ => panic!("expected an access credential"),
    }
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
    let snapshot = history.load(&secret_ref).await.unwrap();
    let credential = snapshot.present().expect("credential");
    assert_eq!(credential.bundle_generation, Some(2));
    assert_eq!(
        credential.current_version.as_option().map(|version| version.version),
        Some(2)
    );
    assert!(credential.unsettled_refresh.as_option().is_none());

    // A later invocation reads the committed successor directly. It must not
    // spend another provider refresh.
    let later = acquire_request("invocation-2");
    let acquire_credential_response::Result::Credential(later_sealed) =
        acquire_over_nats(&executor, &acquire_subject, &later).await
    else {
        panic!("later invocation must return a sealed credential");
    };
    let later_reply = opened_reply(&later_sealed, &executor_xkey, &service_xkey);
    assert_eq!(
        later_reply
            .access_metadata
            .as_option()
            .map(|metadata| metadata.credential_generation),
        Some(2)
    );
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    // The original request can only recover metadata after its one publication.
    let acquire_credential_response::Result::Status(retry) =
        acquire_over_nats(&executor, &acquire_subject, &request).await
    else {
        panic!("retry must return status without republishing the credential");
    };
    assert_eq!(retry.acquisition_ref, status.acquisition_ref);
    assert!(matches!(retry.custody, Some(acquisition_status::Custody::Succeeded(_))));
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    key_paused.store(true, Ordering::SeqCst);
    let rejected = acquire_request("invocation-after-key-pause");
    let acquire_credential_response::Result::Status(rejected) =
        acquire_over_nats(&executor, &acquire_subject, &rejected).await
    else {
        panic!("a paused key must return failure status without publishing credentials");
    };
    let Some(acquisition_status::Custody::Failed(failure)) = rejected.custody else {
        panic!("a paused key must fail custody");
    };
    assert_eq!(
        failure.reason.as_known(),
        Some(trogonai_proto::secrets::broker::v1alpha1::AcquisitionFailureReason::KeyDenied)
    );
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    key_paused.store(false, Ordering::SeqCst);
    let revision = registration.registration_revision;
    executor_owner
        .withdraw(revision, registration)
        .await
        .expect("withdraw executor");
    let withdrawn = acquire_request("invocation-after-executor-withdrawal");
    let acquire_credential_response::Result::Status(withdrawn) =
        acquire_over_nats(&executor, &acquire_subject, &withdrawn).await
    else {
        panic!("a withdrawn executor must receive metadata only");
    };
    let Some(acquisition_status::Custody::Failed(failure)) = withdrawn.custody else {
        panic!("a withdrawn executor must fail custody");
    };
    assert_eq!(
        failure.reason.as_known(),
        Some(trogonai_proto::secrets::broker::v1alpha1::AcquisitionFailureReason::Denied)
    );
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("Broker stops")
        .expect("Broker task")
        .expect("Broker serve");
    let initial_id = acquisition_stream_id(status.acquisition_ref.as_option().expect("original reference")).unwrap();
    let later_id = acquisition_stream_id(later_reply.acquisition_ref.as_option().expect("later reference")).unwrap();
    let credential_id = credential_history_stream_id(&parent(), &secret_ref).unwrap();
    let mut receipts = event_receipts(history.inner(), &credential_id, "Credential history").await;
    let orig = event_receipts(&stores.acquisition, &initial_id, "Initial acquisition").await;
    assert_eq!(
        orig.iter()
            .filter(|event| event["event_type"] == AcquisitionReplyReserved::FULL_NAME)
            .count(),
        1
    );
    let orig_custody = event_receipts(&stores.custody, &initial_id, "Initial custody operation").await;
    assert_eq!(
        orig_custody
            .iter()
            .filter(|event| event["action"] == "RefreshLinked")
            .count(),
        1
    );
    receipts.extend(orig);
    receipts.extend(orig_custody);
    receipts.extend(event_receipts(&stores.acquisition, &later_id, "Later acquisition").await);
    receipts.extend(event_receipts(&stores.custody, &later_id, "Later custody operation").await);
    let rejected_id = acquisition_stream_id(rejected.acquisition_ref.as_option().expect("rejected reference")).unwrap();
    receipts.extend(event_receipts(&stores.acquisition, &rejected_id, "Acquisition after key pause").await);
    receipts.extend(event_receipts(&stores.custody, &rejected_id, "Custody after key pause").await);
    let ledger = serde_json::json!({
        "jetstream_events": receipts,
        "provider_fixture_calls": provider_calls.load(Ordering::SeqCst),
        "sealed_replies_after_original_retry": 0,
    });
    println!("BROKER_ACQUISITION_LEDGER {ledger}");
}
