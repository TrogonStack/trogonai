#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Local Broker acceptance for a refresh-required stored OAuth acquisition.
//!
//! Deployed Linear acceptance remains pending. This case uses a fake provider
//! transport and local in-memory custody; it does not call a provider, OpenBao
//! or KMS. It exercises the production Broker, custody, refresh, rotation and
//! credential-history state machines.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use buffa::{Message as _, MessageField, MessageName as _};
use buffa_types::google::protobuf::Timestamp;
use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use trogon_credential_domain::{CredentialOwnerId, CredentialVersion};
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::{CommandExecution, ReadFrom, ReadStreamRequest, StreamRead};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::{
    SecretMaterial, SecretStoreCasError, SecretStoreTokenSetCompareAndSet, SecretStoreTokenSetGet, TokenSetId,
    TokenSetLocator, TokenSetRef, TokenSetStoreError,
};
use trogon_secrets_service::broker::ports::{
    AdmissionContext, AdmissionLease, AdmittedAcquisition, BrokerAdmission, CustodyAdmission, CustodyAdmissionGrant,
    CustodyCallContext, CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest, OriginalReplyPublisher,
    ReplyPublishError, RestoreFencePort, TenantDirectory,
};
use trogon_secrets_service::broker::store::{BrokerStoreConfig, BrokerStores, acquisition_stream_id};
use trogon_secrets_service::broker::{BrokerRuntime, CommittedCustody, CustodyRuntime};
use trogon_secrets_service::broker_credential_history::{
    CredentialHistoryStore, CredentialHistoryStoreConfig, CredentialHistorySubjects, PromoteTokenSet,
    credential_history_stream_id,
};
use trogon_secrets_service::broker_material::{
    AdmittedOAuthMaterial, BindingError, CredentialBindingSource, CustodyRefreshDispatch, NkeysReplySealer,
    OpenedTokenSet, PreparedTokenSetSeal, RecipientError, RecipientKeySource, RefreshProfile, RefreshProfileError,
    RefreshProfileSource, RefreshTokenOmission, RefreshTokenSetSealer, RegisteredRecipient, SelectedCredential,
    StoreTokenSetCandidate, StoredOAuthMaterial, TokenSetOpenError, TokenSetOpener, TokenSetPlaintext,
    TokenSetSealBinding, TokenSetSealError, ValidityPolicy,
};
use trogon_secrets_service::provider_grants::{
    ClientAuthentication, OAuthResponseSpec, ProviderGrantEffects, ProviderHttp, ProviderHttpError,
    ProviderHttpRequest, ProviderHttpResponse, ScopeNormalization, ScopeSeparator, TokenEndpoint,
};
use trogon_secrets_service::{ReleaseCaller, RequesterXkey, TenantAccount};
use trogon_std::SecretString;
use trogon_std::time::FixedEpochClock;
use trogonai_proto::connections::audit::v1alpha1::GrantedUse;
use trogonai_proto::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, ConnectionRef,
    CredentialBinding, CredentialOperationId, CredentialResourceParent, CredentialRoleName, GrantedAuthority,
    InvocationId, PrincipalId, ProjectResourceParent, ProviderScope, ScopeEvidence, StagePromotionBinding,
    StagePromotionProtection, access_expiry::Evidence, credential_resource_parent,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::broker::custody::v1alpha1::{CustodyOperationEvent, custody_operation_event};
use trogonai_proto::secrets::broker::v1alpha1::{
    AcquireCredentialRequest, AcquisitionAcceptance, AcquisitionMethod, AcquisitionPurpose, AcquisitionRecipient,
    AcquisitionReplyReserved, ConnectorCredentialUse, CredentialReply, SealedCredentialReply, StoredOAuthGrant,
    acquisition_method, acquisition_purpose, acquisition_status, connector_credential_use, credential_reply,
};
use trogonai_proto::secrets::credentials::v1alpha1::{CredentialPurpose, PromoteTokenBundle, TokenBundle};
use trogonai_proto::secrets::v1alpha1::{SecretRef, SecretVersionRef};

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

#[derive(Clone, Copy, Debug)]
struct Projection {
    version: u64,
    bundle_generation: u64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct FixtureTokenSet {
    access_token: String,
    refresh_token: Option<String>,
    access_expiry_at: Option<u64>,
    refresh_token_expires_at: Option<u64>,
    granted_scope: Option<Vec<String>>,
    bundle_generation: u64,
    operation_id: String,
    fence: u64,
}

fn expiry_seconds(expiry: &AccessExpiry) -> Option<u64> {
    match expiry.evidence.as_ref() {
        Some(Evidence::ReportedExpiresAt(at)) | Some(Evidence::DocumentedExpiresAt(at)) => {
            u64::try_from(at.seconds).ok()
        }
        _ => None,
    }
}

impl FixtureTokenSet {
    fn from_plaintext(plaintext: &TokenSetPlaintext) -> Self {
        Self {
            access_token: plaintext.access_token.as_str().to_owned(),
            refresh_token: plaintext.refresh_token.as_ref().map(|token| token.as_str().to_owned()),
            access_expiry_at: expiry_seconds(&plaintext.access_expiry),
            refresh_token_expires_at: plaintext
                .refresh_token_expires_at
                .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs()),
            granted_scope: plaintext.granted_scope.clone(),
            bundle_generation: plaintext.bundle_generation,
            operation_id: plaintext.operation_id.clone(),
            fence: plaintext.fence,
        }
    }

    fn into_opened(self) -> OpenedTokenSet {
        let access_expiry = match self.access_expiry_at {
            Some(seconds) => AccessExpiry {
                evidence: Some(Evidence::ReportedExpiresAt(Box::new(Timestamp {
                    seconds: seconds as i64,
                    nanos: 0,
                    ..Default::default()
                }))),
            },
            None => AccessExpiry {
                evidence: Some(Evidence::Unknown(Box::default())),
            },
        };
        OpenedTokenSet {
            access_token: SecretString::new(self.access_token).unwrap(),
            refresh_token: self.refresh_token.map(|token| SecretString::new(token).unwrap()),
            access_expiry,
            refresh_token_expires_at: self
                .refresh_token_expires_at
                .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
            granted_scope: self.granted_scope,
            bundle_generation: self.bundle_generation,
            operation_id: self.operation_id,
            fence: self.fence,
        }
    }
}

#[derive(Clone)]
struct FixtureTokenOpener;

impl TokenSetOpener for FixtureTokenOpener {
    async fn open(
        &self,
        sealed: &[u8],
        binding: &TokenSetSealBinding,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<OpenedTokenSet, TokenSetOpenError> {
        let token_set: FixtureTokenSet = serde_json::from_slice(sealed).map_err(|_| TokenSetOpenError::Malformed)?;
        if token_set.bundle_generation != binding.bundle_generation {
            return Err(TokenSetOpenError::Integrity);
        }
        Ok(token_set.into_opened())
    }
}

#[derive(Clone)]
struct FixtureTokenSealer;

struct FixturePreparedSeal {
    binding: TokenSetSealBinding,
    deadline: tokio::time::Instant,
}

impl RefreshTokenSetSealer for FixtureTokenSealer {
    type Prepared = FixturePreparedSeal;

    async fn prepare_refresh_seal(
        &self,
        binding: &TokenSetSealBinding,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<Self::Prepared, TokenSetSealError> {
        Ok(FixturePreparedSeal {
            binding: binding.clone(),
            deadline: tokio::time::Instant::now() + Duration::from_secs(120),
        })
    }
}

impl PreparedTokenSetSeal for FixturePreparedSeal {
    fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }

    fn seal(self, plaintext: &TokenSetPlaintext) -> Result<Vec<u8>, TokenSetSealError> {
        assert_eq!(plaintext.bundle_generation, self.binding.bundle_generation);
        serde_json::to_vec(&FixtureTokenSet::from_plaintext(plaintext)).map_err(|_| TokenSetSealError::Internal)
    }
}

#[derive(Clone)]
struct VersionedTokenStore {
    values: Arc<Mutex<BTreeMap<(TokenSetLocator, u64), String>>>,
    projection: Arc<Mutex<Projection>>,
    history: History,
    secret_ref: SecretRef,
}

impl VersionedTokenStore {
    fn new(history: History, secret_ref: SecretRef, projection: Arc<Mutex<Projection>>) -> Self {
        Self {
            values: Arc::new(Mutex::new(BTreeMap::new())),
            projection,
            history,
            secret_ref,
        }
    }

    fn seed(&self, token_set: &TokenSetRef, plaintext: Vec<u8>) {
        self.values.lock().unwrap().insert(
            (token_set.locator().clone(), token_set.version().get()),
            STANDARD.encode(plaintext),
        );
    }
}

impl SecretStoreTokenSetGet for VersionedTokenStore {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        _correlation_id: &trogon_credential_domain::AuditCorrelationId,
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
        let value = self
            .values
            .lock()
            .unwrap()
            .get(&(token_set.locator().clone(), token_set.version().get()))
            .cloned()
            .ok_or_else(|| TokenSetStoreError::VersionMissing {
                token_set: token_set.clone(),
            })?;
        Ok(SecretMaterial::Plaintext(SecretString::new(value).unwrap()))
    }
}

impl SecretStoreTokenSetCompareAndSet for VersionedTokenStore {
    async fn compare_and_set_token_set(
        &self,
        expected: &TokenSetRef,
        value: SecretString,
        _correlation_id: &trogon_credential_domain::AuditCorrelationId,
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
        let mut values = self.values.lock().unwrap();
        let current = values
            .keys()
            .filter(|(locator, _)| locator == expected.locator())
            .map(|(_, version)| *version)
            .max()
            .unwrap_or(0);
        if current != expected.version().get() {
            return Err(SecretStoreCasError::VersionConflict);
        }
        let successor = expected
            .version()
            .get()
            .checked_add(1)
            .ok_or(SecretStoreCasError::NotWritable)?;
        values.insert((expected.locator().clone(), successor), value.as_str().to_owned());
        drop(values);
        let mut projection = self.projection.lock().unwrap();
        projection.version = successor;
        projection.bundle_generation = projection.bundle_generation.checked_add(1).unwrap();
        Ok(TokenSetRef::new(
            expected.locator().clone(),
            CredentialVersion::new(successor).unwrap(),
        ))
    }
}

#[derive(Clone)]
struct FixtureBindings {
    secret_ref: SecretRef,
    tenant: NodeId,
    projection: Arc<Mutex<Projection>>,
}

impl CredentialBindingSource for FixtureBindings {
    async fn select(&self, _request: &CustodyMaterialRequest) -> Result<SelectedCredential, BindingError> {
        let projection = *self.projection.lock().unwrap();
        Ok(SelectedCredential {
            secret_ref: self.secret_ref.clone(),
            store_ref: token_set_ref(projection.version),
            binding: CredentialBinding {
                role: MessageField::some(CredentialRoleName {
                    value: "oauth".to_owned(),
                }),
                secret_ref: MessageField::some(self.secret_ref.clone()),
                binding_generation: 1,
                borrowed: false,
            },
            lifecycle: trogonai_proto::secrets::credentials::v1alpha1::CredentialLifecycle::Active,
            bundle_generation: projection.bundle_generation,
            last_fence: 0,
            unsettled_refresh: false,
            seal_binding: TokenSetSealBinding {
                tenant_id: self.tenant.clone(),
                secret_ref: self.secret_ref.clone(),
                purpose: CredentialPurpose::Live,
                bundle_generation: projection.bundle_generation,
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
    calls: Arc<AtomicUsize>,
    history: History,
    secret_ref: SecretRef,
}

#[async_trait]
impl ProviderHttp for FixtureProvider {
    async fn post(&self, _request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        Ok(ProviderHttpResponse {
            status: 200,
            retry_after: None,
            body: br#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600,"refresh_token":"new-refresh","scope":"read"}"#.to_vec(),
        })
    }
}

#[derive(Clone)]
struct FixtureRecipients {
    executor_public: String,
}

impl RecipientKeySource for FixtureRecipients {
    async fn resolve(&self, recipient: &AcquisitionRecipient) -> Result<RegisteredRecipient, RecipientError> {
        Ok(RegisteredRecipient {
            principal_id: recipient.principal_id.as_option().cloned().unwrap_or_default(),
            registration_revision: recipient.registration_revision,
            recovery_fence: recipient.recovery_fence,
            xkey: RequesterXkey::parse(&self.executor_public).unwrap(),
        })
    }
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
    tenant: NodeId,
}

impl TenantDirectory for FixtureTenants {
    type Error = Infallible;

    async fn tenant_node(&self, _tenant: &TenantAccount) -> Result<NodeId, Self::Error> {
        Ok(self.tenant.clone())
    }
}

#[derive(Clone)]
struct FixtureFence;

impl RestoreFencePort for FixtureFence {
    type Error = Infallible;

    async fn current(&self) -> Result<u64, Self::Error> {
        Ok(1)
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
    executor_public: String,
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
            connection_ref: MessageField::some(ConnectionRef::default()),
            authorization_generation: 1,
            credential_role: MessageField::some(CredentialRoleName {
                value: "oauth".to_owned(),
            }),
            destination: MessageField::some(EgressHost {
                host: "api.linear.app".to_owned(),
                port: 443,
            }),
            method: MessageField::some(AcquisitionMethod {
                method: Some(acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
                    provider_app_ref: MessageField::some(Default::default()),
                }))),
            }),
            recipient: MessageField::some(AcquisitionRecipient {
                principal_id: MessageField::some(PrincipalId {
                    value: SERVICE.to_owned(),
                }),
                registration_revision: 1,
                recovery_fence: 1,
                reply_key_sha256: Sha256::digest(self.executor_public.as_bytes()).to_vec(),
            }),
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
struct FixtureCustodyAdmission {
    history: History,
    secret_ref: SecretRef,
    accepted: Arc<Mutex<Option<AcquisitionAcceptance>>>,
}

impl CustodyAdmission for FixtureCustodyAdmission {
    type Error = Infallible;

    async fn authorize(&self, _context: &CustodyCallContext) -> Result<CustodyAdmissionGrant, Self::Error> {
        let snapshot = self.history.load(&self.secret_ref).await.unwrap();
        let credential = snapshot.present().expect("credential history");
        Ok(CustodyAdmissionGrant {
            acceptance: self.accepted.lock().unwrap().clone().expect("admission"),
            credential_generation: credential.bundle_generation.expect("bundle generation"),
        })
    }
}

#[derive(Clone, Default)]
struct RecordingPublisher {
    credential: Arc<Mutex<Option<SealedCredentialReply>>>,
}

impl OriginalReplyPublisher for RecordingPublisher {
    async fn publish(&mut self, credential: SealedCredentialReply) -> Result<(), ReplyPublishError> {
        *self.credential.lock().unwrap() = Some(credential);
        Ok(())
    }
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
    let _server = JetStreamTestServer::start().await;
    let jetstream = _server.jetstream().await;
    let stores = BrokerStores::open(jetstream.clone(), BrokerStoreConfig::default())
        .await
        .expect("broker stores");
    let secret_ref = secret_ref();
    let history = CredentialHistoryStore::open(jetstream, CredentialHistoryStoreConfig::new(parent()))
        .await
        .expect("credential history");
    promote(&history).await;

    let projection = Arc::new(Mutex::new(Projection {
        version: 1,
        bundle_generation: 1,
    }));
    let token_store = VersionedTokenStore::new(history.clone(), secret_ref.clone(), projection.clone());
    token_store.seed(
        &token_set_ref(1),
        serde_json::to_vec(&FixtureTokenSet {
            access_token: "expired-access".to_owned(),
            refresh_token: Some("refresh-1".to_owned()),
            access_expiry_at: Some(now - 100),
            refresh_token_expires_at: None,
            granted_scope: Some(vec!["read".to_owned()]),
            bundle_generation: 1,
            operation_id: "initial-op".to_owned(),
            fence: 1,
        })
        .unwrap(),
    );

    let provider = FixtureProvider {
        calls: Arc::new(AtomicUsize::new(0)),
        history: history.clone(),
        secret_ref: secret_ref.clone(),
    };
    let provider_calls = Arc::clone(&provider.calls);
    let bindings = FixtureBindings {
        secret_ref: secret_ref.clone(),
        tenant: tenant_node(),
        projection: Arc::clone(&projection),
    };
    let opener = FixtureTokenOpener;
    let refresh = CustodyRefreshDispatch::new(
        bindings.clone(),
        token_store.clone(),
        FixtureKeyPolicy,
        opener.clone(),
        FixtureTokenSealer,
        history.clone(),
        trogon_secrets_service::broker_material::SecretStoreTokenSetRotation::new(token_store.clone()),
        FixtureProfiles,
        ProviderGrantEffects::new(provider, move || UNIX_EPOCH + Duration::from_secs(now)),
        FixedEpochClock::from_secs(now),
        StoreTokenSetCandidate::new(token_store.clone(), opener.clone()),
    )
    .with_operation_writer(stores.custody.clone());
    let material = AdmittedOAuthMaterial::new(
        StoredOAuthMaterial::new(
            bindings,
            token_store.clone(),
            FixtureKeyPolicy,
            opener,
            FixtureRecipients {
                executor_public: executor_xkey.public_key(),
            },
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
        },
        material,
        FixtureKeyPolicy,
    );
    let custody = CommittedCustody::new(acquisition_store.clone(), custody);
    let runtime = BrokerRuntime::new(
        acquisition_store,
        FixtureAdmission {
            executor_public: executor_xkey.public_key(),
            accepted: Arc::clone(&accepted),
        },
        custody,
        FixtureKeyPolicy,
        FixtureTenants { tenant: tenant_node() },
        FixtureFence,
    );

    let caller = ReleaseCaller::from_subject(&format!(
        "{tenant_account}.secrets.v1.service.{SERVICE}.SecretExchangeService.ResolveForRelease"
    ))
    .unwrap();
    let request = acquire_request("invocation-1");
    let mut publisher = RecordingPublisher::default();
    let status = runtime
        .acquire(&caller, request.clone(), &request.encode_to_vec(), &mut publisher)
        .await
        .expect("broker acquisition");
    assert!(matches!(
        status.custody,
        Some(acquisition_status::Custody::Succeeded(_))
    ));
    let sealed = publisher.credential.lock().unwrap().clone().expect("credential");
    let reply = opened_reply(&sealed, &executor_xkey, &service_xkey);
    assert_eq!(
        reply
            .access_metadata
            .as_option()
            .map(|metadata| metadata.credential_generation),
        Some(2)
    );
    match reply.credential {
        Some(credential_reply::Credential::AccessCredential(token)) => {
            assert_eq!(token, b"new-access");
        }
        other => panic!("unexpected credential: {other:?}"),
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
    let mut later_publisher = RecordingPublisher::default();
    let later_status = runtime
        .acquire(&caller, later.clone(), &later.encode_to_vec(), &mut later_publisher)
        .await
        .expect("later acquisition");
    assert!(matches!(
        later_status.custody,
        Some(acquisition_status::Custody::Succeeded(_))
    ));
    let later_reply = opened_reply(
        &later_publisher
            .credential
            .lock()
            .unwrap()
            .clone()
            .expect("later credential"),
        &executor_xkey,
        &service_xkey,
    );
    assert_eq!(
        later_reply
            .access_metadata
            .as_option()
            .map(|metadata| metadata.credential_generation),
        Some(2)
    );
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    // Retrying the original acquisition returns the durable status and does
    // not republish or redispatch a provider refresh.
    let mut retry_publisher = RecordingPublisher::default();
    let retry = runtime
        .acquire(&caller, request.clone(), &request.encode_to_vec(), &mut retry_publisher)
        .await
        .expect("retry acquisition");
    assert!(matches!(retry.custody, Some(acquisition_status::Custody::Succeeded(_))));
    assert!(retry_publisher.credential.lock().unwrap().is_none());
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    let initial_id = acquisition_stream_id(status.acquisition_ref.as_option().expect("original reference")).unwrap();
    let later_id = acquisition_stream_id(later_status.acquisition_ref.as_option().expect("later reference")).unwrap();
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
    let ledger = serde_json::json!({
        "jetstream_events": receipts,
        "provider_fixture_calls": provider_calls.load(Ordering::SeqCst),
        "sealed_replies_after_original_retry": 0,
    });
    println!("BROKER_ACQUISITION_LEDGER {ledger}");
}
