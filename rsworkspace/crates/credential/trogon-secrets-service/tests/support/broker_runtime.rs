use std::collections::{HashMap, hash_map::Entry};
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use async_nats::{Client, ConnectOptions};
use async_trait::async_trait;

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;

use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};

use tokio_util::sync::CancellationToken;
use trogon_credential_domain::{CredentialOwnerId, CredentialVersion};
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::CommandExecution;
use trogon_key_management::{
    KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyOperationError, KeyPurpose,
    KeyRef, KeyState, TenantId,
};
use trogon_key_management_openbao::OpenBaoTransit;
use trogon_nats::test_support::TlsTestServer;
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
    ProviderHttpRequest, ProviderHttpResponse, ScopeNormalization, ScopeSeparator, TokenEndpoint,
};
use trogon_secrets_service::{AdmissionLimit, RequesterXkey, TenantAccount, broker_nats};
use trogon_std::SecretString;
use trogon_std::time::SystemClock;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, ConnectionRef,
    CredentialBinding, CredentialOperationId, CredentialResourceParent, CredentialRoleName, GrantedAuthority,
    InvocationId, PrincipalId, ProjectResourceParent, ProviderAppId, ProviderAppParent, ProviderAppRef, ProviderScope,
    ScopeEvidence, StagePromotionBinding, StagePromotionProtection, access_expiry::Evidence,
    credential_resource_parent, provider_app_parent,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquisitionEvidence, AcquisitionMethod, AcquisitionPurpose, AcquisitionRecipient,
    ConnectorCredentialUse, StoredOAuthGrant, acquisition_method, acquisition_purpose, connector_credential_use,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialPurpose, PromoteTokenBundle, TokenBundle};

use openbao_fixture::OpenBaoFixture;

#[path = "broker_reopen.rs"]
mod broker_reopen;
use broker_reopen::{BrokerAuthorization, BrokerSetup, BrokerTransport};

const SERVICE: &str = "relay";
const GRANT: &str = "grant";
const MODELS: &str = "models";
const OPENROUTER_KEY: &str = "key";
const OPENROUTER_LIFETIME: Duration = Duration::from_secs(3600);

// The signed HTTP binding in the relay restricts method and path. Custody
// independently matches the full project/grant/binding and pins the host.
#[derive(Clone, Copy)]
enum FixtureTarget {
    ChatGpt,
    OpenRouter,
}

impl FixtureTarget {
    fn host(self) -> &'static str {
        match self {
            Self::ChatGpt => "api.openai.com",
            Self::OpenRouter => "openrouter.ai",
        }
    }

    fn lifetime(self) -> Duration {
        match self {
            Self::ChatGpt => Duration::from_secs(8 * 3600),
            Self::OpenRouter => OPENROUTER_LIFETIME,
        }
    }

    fn routes(self) -> &'static [&'static str] {
        match self {
            Self::ChatGpt => &[GRANT, MODELS],
            Self::OpenRouter => &[OPENROUTER_KEY],
        }
    }
}

// A managed route is only a lookup key. The protected grant, exact permission,
// ownership, workload and egress policy are read independently at each use.
#[async_trait]
pub(crate) trait LiveGrant: Send + Sync {
    async fn resolve(&self, evidence: &mut AcquisitionEvidence) -> Result<(), ()>;
}

#[derive(Clone)]
struct PinnedGrant {
    authority: Option<Arc<dyn LiveGrant>>,
    id: String,
    expires_at: Option<SystemTime>,
    replacement: Option<(InvocationId, AcquisitionPurpose)>,
}

// One registry per executor. Only the local issuer can replace a route's
// exact grant after it has been activated in the protected history.
#[derive(Clone)]
pub(crate) struct GrantPins {
    target: FixtureTarget,
    boot: Option<String>,
    routes: Arc<Mutex<HashMap<&'static str, PinnedGrant>>>,
}

impl GrantPins {
    fn new(target: FixtureTarget, boot: Option<String>) -> Self {
        let mut routes = HashMap::new();
        if boot.is_none() {
            // Standalone broker tests use literal, preconfigured grants.
            for &name in target.routes() {
                routes.insert(
                    name,
                    PinnedGrant {
                        authority: None,
                        id: name.into(),
                        expires_at: None,
                        replacement: None,
                    },
                );
            }
        }
        Self {
            target,
            boot,
            routes: Arc::new(Mutex::new(routes)),
        }
    }

    async fn resolve(&self, id: &str, evidence: &mut AcquisitionEvidence) -> Result<(), AdmissionError> {
        let (authority, expiration) = {
            let routes = self.routes.lock().map_err(|_| AdmissionError::Unavailable)?;
            let pin = routes
                .values()
                .find(|pin| pin.id == id)
                .ok_or(AdmissionError::Denied("grant withdrawn"))?;
            (pin.authority.clone(), pin.expires_at)
        };
        match (authority, expiration) {
            (Some(authority), Some(until)) if until > SystemTime::now() => {
                authority
                    .resolve(evidence)
                    .await
                    .map_err(|_| AdmissionError::Denied("grant no longer authorized"))?;
                if evidence.deadline.seconds <= 0
                    || SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(evidence.deadline.seconds as u64))
                        != Some(until)
                    || until <= SystemTime::now()
                {
                    return Err(AdmissionError::Denied("stale grant"));
                }
                Ok(())
            }
            (None, expiry) if self.boot.is_none() && expiry.is_none_or(|until| until > SystemTime::now()) => Ok(()),
            _ => Err(AdmissionError::Denied("no grant authority")),
        }
    }

    async fn recheck(&self, accepted: &AcquisitionEvidence) -> Result<(), AdmissionError> {
        let id = if accepted.workload_use.is_set() {
            &accepted.workload_use.grant_ref.grant_id.value
        } else {
            &accepted.granted_use.grant_ref.grant_id.value
        };
        let mut current = accepted.clone();
        self.resolve(id, &mut current).await?;
        (current == *accepted)
            .then_some(())
            .ok_or(AdmissionError::Denied("admission changed"))
    }

    fn admit(&self, request: &AcquireCredentialRequest) -> Result<String, AdmissionError> {
        let now = SystemTime::now();
        let mut routes = self.routes.lock().map_err(|_| AdmissionError::Unavailable)?;
        let pin = routes
            .values_mut()
            .find(|pin| {
                pin.expires_at.map_or(self.boot.is_none(), |end| end > now)
                    && request.r#use == request_for_grant("", &pin.id).r#use
            })
            .ok_or(AdmissionError::Denied("unknown or expired fixture grant or binding"))?;
        let reserved = pin
            .replacement
            .as_ref()
            .filter(|(id, _)| request.invocation_id.as_option() == Some(id));
        match (&request.purpose.purpose, reserved) {
            (Some(acquisition_purpose::Purpose::Initial(_)), None) => {}
            (Some(acquisition_purpose::Purpose::Replacement(_)), Some((_, purpose)))
                if request.purpose.as_option() == Some(purpose) =>
            {
                pin.replacement = None;
            }
            _ => return Err(AdmissionError::Denied("unapproved acquisition purpose")),
        }
        Ok(pin.id.clone())
    }
}
const BINDING: &str = "binding";
const PROJECT: &str = "project";
const CORRELATION: &str = "correlation-1";

type History = CredentialHistoryStore<JetStreamStore<CredentialHistorySubjects>>;

fn secret_ref() -> SecretRef {
    SecretRef { id: "B".repeat(43) }
}

fn staged_ref() -> SecretRef {
    SecretRef { id: "b".repeat(43) }
}

fn executor_scope() -> ExecutorProjectScope {
    ExecutorProjectScope::Only(vec![ProjectId {
        value: PROJECT.to_owned(),
    }])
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
        value: "tenant".to_owned(),
    }
}

fn grant_ref(
    grant: &str,
) -> trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef {
    trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef {
        grant_id: MessageField::some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantId {
                value: grant.to_owned(),
            },
        ),
        resource_parent: MessageField::some(project()),
    }
}

fn token_set_ref(owner: CredentialOwnerId, secret: &SecretRef, version: u64) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::live(owner, TokenSetId::new(&secret.id).unwrap()),
        CredentialVersion::new(version).unwrap(),
    )
}

#[allow(dead_code)] // Also used by the standalone broker acceptance.
fn acquire_request(invocation: &str) -> AcquireCredentialRequest {
    request_for_grant(invocation, GRANT)
}

fn request_for_grant(invocation: &str, grant: &str) -> AcquireCredentialRequest {
    AcquireCredentialRequest {
        r#use: MessageField::some(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProxyBindingRef {
                    grant_ref: MessageField::some(grant_ref(grant)),
                    binding_id: MessageField::some(
                        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProxyBindingId {
                            value: BINDING.to_owned(),
                        },
                    ),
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
            assert_eq!(credential.bundle_generation, Some(token_set.version().get()));
            assert_eq!(
                credential.current_version.as_option().map(|version| version.version),
                Some(token_set.version().get())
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
                    value: "access".to_owned(),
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
struct FixtureProfiles {
    token_endpoint: Option<TokenEndpoint>,
    client_id: Option<String>,
    issuer: String,
    resource: Option<String>,
    authority: GrantedAuthority,
}

impl RefreshProfileSource for FixtureProfiles {
    async fn profile(
        &self,
        _request: &CustodyMaterialRequest,
        selected: &SelectedCredential,
    ) -> Result<RefreshProfile, RefreshProfileError> {
        // A throttled operation leaves the generation unchanged but consumes its fence.
        let fence = selected.last_fence.checked_add(1).ok_or(RefreshProfileError::Denied)?;
        Ok(RefreshProfile {
            operation_id: CredentialOperationId {
                value: format!("refresh-op-{}-{fence}", selected.bundle_generation),
            },
            fence,
            token_endpoint: self.token_endpoint.clone().ok_or(RefreshProfileError::Denied)?,
            client_authentication: ClientAuthentication::None {
                client_id: self.client_id.clone(),
            },
            scope: None,
            resource: self.resource.clone(),
            fixed_parameters: Vec::new(),
            response: OAuthResponseSpec {
                read_earliest_refresh_at: true,
                ..OAuthResponseSpec::rfc6749(ScopeNormalization::Exact, ScopeSeparator::Space)
            },
            refresh_token_omission: RefreshTokenOmission::Consumed,
            granted_authority: self.authority.clone(),
            issuer: self.issuer.clone(),
            store_ref: selected.store_ref.clone(),
            seal_binding: selected.seal_binding.clone(),
        })
    }
}

#[derive(Clone)]
struct JournalCheckedProvider<P> {
    provider: P,
    history: History,
    secret_ref: SecretRef,
}

#[async_trait]
impl<P: ProviderHttp> ProviderHttp for JournalCheckedProvider<P> {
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
            Some(
                format!(
                    "refresh-op-{}-{}",
                    unsettled.expected_bundle_generation, unsettled.fence
                )
                .as_str()
            )
        );
        assert_eq!(Some(unsettled.expected_bundle_generation), credential.bundle_generation);
        assert!(!unsettled.outcome_unknown);
        self.provider.post(request).await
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

type Admissions = Arc<Mutex<HashMap<String, AcquisitionEvidence>>>;

struct FixtureLease {
    admissions: Admissions,
    stream: String,
    deadline: Instant,
}

impl Drop for FixtureLease {
    fn drop(&mut self) {
        self.admissions.lock().unwrap().remove(&self.stream);
    }
}

impl AdmissionLease for FixtureLease {
    type Error = Infallible;

    fn require_live(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn deadline(&self) -> Instant {
        self.deadline
    }
}

#[derive(Clone)]
struct FixtureAdmission {
    grants: GrantPins,
    connection: String,
    recipient: AcquisitionRecipient,
    accepted: Admissions,
}

impl BrokerAdmission for FixtureAdmission {
    type Error = AdmissionError;
    type Lease = FixtureLease;

    async fn admit(
        &self,
        context: &AdmissionContext,
        request: &AcquireCredentialRequest,
    ) -> Result<AdmittedAcquisition<Self::Lease>, Self::Error> {
        if context.runtime_service().as_str() != SERVICE {
            return Err(AdmissionError::Denied("unknown fixture service"));
        }
        let grant = self.grants.admit(request)?;
        let mut acceptance = AcquisitionEvidence {
            r#use: request.r#use.clone(),
            granted_use: MessageField::some(GrantedUse {
                grant_ref: MessageField::some(grant_ref(&grant)),
                ..Default::default()
            }),
            delegated_use: Default::default(),
            workload_use: Default::default(),
            connection_ref: MessageField::some(ConnectionRef {
                connection_id: MessageField::some(ConnectionId {
                    value: self.connection.clone(),
                }),
                resource_parent: MessageField::some(project()),
                ..Default::default()
            }),
            authorization_generation: AUTHORIZATION_GENERATION,
            credential_role: MessageField::some(CredentialRoleName {
                value: "access".to_owned(),
            }),
            destination: MessageField::some(EgressHost {
                host: self.grants.target.host().to_owned(),
                port: 443,
            }),
            method: MessageField::some(AcquisitionMethod {
                method: Some(acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
                    provider_app_ref: MessageField::some(ProviderAppRef {
                        provider_app_id: MessageField::some(ProviderAppId {
                            value: "app".to_owned(),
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
        self.grants.resolve(&grant, &mut acceptance).await?;
        let stream = acquisition_stream_id(context.acquisition_ref()).map_err(|_| AdmissionError::Unavailable)?;
        match self.accepted.lock().unwrap().entry(stream.clone()) {
            Entry::Occupied(_) => return Err(AdmissionError::Denied("acquisition in progress")),
            Entry::Vacant(slot) => {
                slot.insert(acceptance.clone());
            }
        }
        Ok(AdmittedAcquisition {
            acceptance,
            lease: FixtureLease {
                admissions: Arc::clone(&self.accepted),
                stream,
                deadline: Instant::now() + Duration::from_secs(60),
            },
        })
    }

    async fn authorize_status(&self, context: &AdmissionContext) -> Result<(), Self::Error> {
        (context.runtime_service().as_str() == SERVICE)
            .then_some(())
            .ok_or(AdmissionError::Denied("executor"))
    }

    async fn reauthorize(
        &self,
        context: &AdmissionContext,
        lease: &Self::Lease,
        acceptance: &AcquisitionEvidence,
    ) -> Result<(), Self::Error> {
        if context.runtime_service().as_str() != SERVICE
            || acquisition_stream_id(context.acquisition_ref()).map_err(|_| AdmissionError::Unavailable)?
                != lease.stream
            || Instant::now() >= lease.deadline
        {
            return Err(AdmissionError::Denied("admission lease"));
        }
        self.grants.recheck(acceptance).await
    }
}

#[derive(Clone)]
struct FixtureCustodyAdmission<R> {
    grants: GrantPins,
    history: History,
    secret_ref: SecretRef,
    accepted: Admissions,
    recipients: R,
}

impl<R: RecipientKeySource> CustodyAdmission for FixtureCustodyAdmission<R> {
    type Error = AdmissionError;

    async fn authorize(&self, context: &CustodyCallContext) -> Result<CustodyAdmissionGrant, Self::Error> {
        let acquisition = context
            .operation
            .acquisition_ref
            .as_option()
            .expect("committed acquisition");
        let stream = acquisition_stream_id(acquisition).map_err(|_| AdmissionError::Unavailable)?;
        let acceptance = self
            .accepted
            .lock()
            .unwrap()
            .get(&stream)
            .cloned()
            .ok_or(AdmissionError::Denied("missing admission"))?;
        self.grants.recheck(&acceptance).await?;
        let recipient = acceptance
            .recipient
            .as_option()
            .ok_or(AdmissionError::Denied("missing recipient"))?;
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

async fn promote(
    history: &History,
    connection: &str,
    secret_ref: SecretRef,
    authority: GrantedAuthority,
    expiry: AccessExpiry,
) -> Result<(), ()> {
    let parent = parent();
    let connection_id = ConnectionId {
        value: connection.to_owned(),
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
        granted_authority: MessageField::some(authority),
        access_expiry: MessageField::some(expiry),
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
                    authorization_generation: AUTHORIZATION_GENERATION,
                }),
                stage_stream_revision: 1,
            }),
        },
    };
    CommandExecution::new(history.inner(), &command)
        .execute()
        .await
        .map_err(|_| ())?;
    Ok(())
}

type BrokerTask = (
    CancellationToken,
    tokio::task::JoinHandle<Result<(), broker_nats::BrokerNatsError>>,
);
type Launch = Box<dyn Fn(&BrokerStores, &History, &GrantPins) -> BrokerTask + Send + Sync>;

struct BrokerFixture {
    #[allow(dead_code)]
    granted_authority: GrantedAuthority,
    grants: GrantPins,
    _bao: openbao_fixture::OpenBaoContainer,
    executor: Client,
    executor_xkey: XKey,
    service_xkey: XKey,
    executor_owner: JetStreamExecutorRegistrationOwner,
    registration: AuthoritativeExecutorRegistration,
    #[allow(dead_code)] // Only the custody regression test simulates a paused key.
    key_paused: Arc<AtomicBool>,
    jetstream: async_nats::jetstream::Context,
    stores: BrokerStores,
    history: History,
    #[allow(dead_code)]
    secret_ref: SecretRef,
    #[allow(dead_code)]
    cleanup: Option<(OpenBaoSecretStore, TokenSetLocator)>,
    launch: Launch,
    running: Option<BrokerTask>,
}

impl BrokerFixture {
    /// Adds each server to `servers` as soon as it runs, so that when a later step
    /// panics the caller decides when its container is removed.
    #[allow(clippy::too_many_arguments)]
    async fn start(
        servers: &mut Vec<TlsTestServer>,
        tenant_account: &str,
        connection: &str,
        original: TokenSetPlaintext,
        token_endpoint: impl Into<Option<TokenEndpoint>>,
        client_id: Option<String>,
        provider: impl ProviderHttp + Clone,
        openbao: OpenBaoFixture,
    ) -> Self {
        let token_endpoint = token_endpoint.into();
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
        let nats = servers.push_mut(TlsTestServer::start_with_configuration(&configuration).await);
        let broker_client = ConnectOptions::new()
            .require_tls(true)
            .add_root_certificates(nats.ca())
            .nkey(broker_key.seed().expect("Broker test identity"))
            .connect(nats.address())
            .await
            .expect("connect Broker");
        let executor = ConnectOptions::new()
            .require_tls(true)
            .add_root_certificates(nats.ca())
            .nkey(executor_key.seed().expect("executor test identity"))
            .custom_inbox_prefix(inbox)
            .connect(nats.address())
            .await
            .expect("connect executor");
        let restore_key = KeyPair::new_user();
        let restore_configuration = format!(
            "jetstream {{store_dir: \"/data\"}}\nauthorization {{users: [{{nkey: \"{}\"}}]}}",
            restore_key.public_key()
        );
        let restore_server = servers.push_mut(TlsTestServer::start_with_configuration(&restore_configuration).await);
        let restore_client = ConnectOptions::new()
            .require_tls(true)
            .add_root_certificates(restore_server.ca())
            .nkey(restore_key.seed().unwrap())
            .connect(restore_server.address())
            .await
            .unwrap();
        let setup = BrokerSetup {
            transport: BrokerTransport {
                broker: broker_client,
                restore: restore_client,
                executor,
            },
            openbao,
            secret: secret_ref(),
            owner: CredentialOwnerId::new(PROJECT).unwrap(),
            issuer: original.issuer.clone(),
            resource: original.resource.clone(),
            authorization: BrokerAuthorization::Enroll(Box::new(original)),
            token_endpoint,
            client_id,
            grant_suffix: None,
        };
        Self::open(tenant_account, connection, setup, provider)
            .await
            .expect("open disposable broker")
    }

    async fn open(
        tenant_account: &str,
        connection: &str,
        setup: BrokerSetup,
        provider: impl ProviderHttp + Clone,
    ) -> Result<Self, ()> {
        let BrokerSetup {
            transport,
            openbao,
            secret: secret_ref,
            owner,
            authorization,
            token_endpoint,
            client_id,
            issuer,
            resource,
            grant_suffix,
        } = setup;
        let target = if token_endpoint.is_some() {
            FixtureTarget::ChatGpt
        } else {
            if matches!(&authorization, BrokerAuthorization::Enroll(token) if token.refresh_token.is_some())
                || client_id.is_some()
                || issuer != "https://openrouter.ai"
                || resource.as_deref() != Some("https://openrouter.ai/api/v1/key")
            {
                return Err(());
            }
            FixtureTarget::OpenRouter
        };
        let executor_xkey = XKey::new();
        let service_xkey = XKey::new();
        let reply_sealer =
            NkeysReplySealer::from_seed(&SecretString::new(service_xkey.seed().expect("service seed")).unwrap())
                .unwrap();
        let BrokerTransport {
            broker: broker_client,
            restore: restore_client,
            executor,
        } = transport;
        let jetstream = async_nats::jetstream::new(broker_client.clone());
        let restore_js = async_nats::jetstream::new(restore_client);
        let tenants = FixtureTenants {
            account: TenantAccount::parse(tenant_account).map_err(|_| ())?,
            tenant: tenant_node(),
        };
        let reopen = authorization.reopens();
        let config = BrokerStoreConfig::default();
        if reopen {
            jetstream.get_stream(&config.acquisition_stream).await.map_err(|_| ())?;
            jetstream.get_stream(&config.custody_stream).await.map_err(|_| ())?;
        }
        let stores = BrokerStores::open(jetstream.clone(), config).await.map_err(|_| ())?;
        let history = CredentialHistoryStore::open(jetstream.clone(), CredentialHistoryStoreConfig::new(parent()))
            .await
            .map_err(|_| ())?;
        let initial = token_set_ref(owner, &secret_ref, 1);
        let (owners, existing) =
            broker_reopen::bind(&jetstream, &history, connection, &secret_ref, &initial, reopen).await?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| ())?;
        let broker_reopen::ExecutorHistory {
            fence: restore_fence,
            owner: executor_owner,
            revision: previous,
            epoch: restore_epoch,
            expires_at,
        } = broker_reopen::executor_history(&jetstream, &restore_js, &authorization, target, &tenants).await?;
        let lifetime = expires_at.duration_since(SystemTime::now()).map_err(|_| ())?;
        if lifetime.as_secs() == 0 {
            return Err(());
        }
        let (transit_token, store_token, sealing_key) = broker_reopen::scoped_tokens(
            &http,
            &openbao,
            &initial,
            lifetime,
            existing.as_ref().map(|current| current.version),
            grant_suffix.is_some(),
        )
        .await?;
        let issued_at = SystemTime::now();
        let registration = AuthoritativeExecutorRegistration {
            tenant_id: tenant_node(),
            tenant_account: tenants.account.clone(),
            principal_id: PrincipalId {
                value: SERVICE.to_owned(),
            },
            registration_revision: previous.checked_add(1).ok_or(())?,
            recovery_fence: restore_epoch,
            reply_xkey: RequesterXkey::parse(&executor_xkey.public_key()).expect("executor key"),
            project_scope: executor_scope(),
            issued_at,
            expires_at,
        };
        let key_ref = KeyRef::new("token-set-key").expect("test key");
        let key_paused = Arc::new(AtomicBool::new(false));
        let address = openbao.address.clone();
        let paused = key_paused.clone();
        let envelope = move || {
            let mut transit = OpenBaoTransit::with_http(
                http.clone(),
                url::Url::parse(&address).expect("endpoint"),
                transit_token.clone(),
                Duration::from_secs(5),
                FixtureKeyAdmission(Arc::clone(&paused)),
            )
            .expect("build Transit adapter");
            transit
                .bind_key(key_ref.clone(), "token-set-test".to_owned(), sealing_key.clone())
                .expect("bind key");
            KsmTokenSetEnvelope::new(FixtureKeySeries(key_ref.clone()), transit)
        };
        let authority = if let BrokerAuthorization::Enroll(original) = authorization {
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
                .map_err(|_| ())?;
            openbao.try_provision(&initial, &sealed).await?;
            let authority = GrantedAuthority {
                scopes: original
                    .granted_scope
                    .unwrap_or_default()
                    .into_iter()
                    .map(|value| ProviderScope { value })
                    .collect(),
                resource_refs: vec![],
                evidence: match target {
                    FixtureTarget::ChatGpt => ScopeEvidence::ProviderReported,
                    FixtureTarget::OpenRouter => ScopeEvidence::DocumentedOmission,
                }
                .into(),
            };
            promote(
                &history,
                connection,
                secret_ref.clone(),
                authority.clone(),
                original.access_expiry,
            )
            .await?;
            authority
        } else {
            existing.ok_or(())?.authority
        };
        executor_owner
            .issue(previous, registration.clone())
            .await
            .map_err(|_| ())?;
        let recipients = ExecutorRegistrationAuthority::new(executor_owner.clone(), tenants.clone());
        let granted_authority = authority.clone();
        let profile = FixtureProfiles {
            token_endpoint,
            client_id,
            issuer,
            resource,
            authority,
        };
        let connection = connection.to_owned();
        let address = openbao.address.clone();
        let issued = registration.clone();
        let cleanup = if grant_suffix.is_some() {
            Some((
                OpenBaoSecretStore::new(&address, store_token.as_str(), OpenBaoTransport::PlaintextAllowed)
                    .map_err(|_| ())?,
                initial.locator().clone(),
            ))
        } else {
            None
        };
        let reference = secret_ref.clone();
        let grants = GrantPins::new(target, grant_suffix);
        let start_broker = move |stores: &BrokerStores, history: &History, active_grants: &GrantPins| {
            let token_store = VersionedTokenStore {
                inner: OpenBaoSecretStore::new(&address, store_token.as_str(), OpenBaoTransport::PlaintextAllowed)
                    .expect("scoped OpenBao KV store"),
                history: history.clone(),
                secret_ref: secret_ref.clone(),
            };

            let provider = JournalCheckedProvider {
                provider: provider.clone(),
                history: history.clone(),
                secret_ref: secret_ref.clone(),
            };
            let bindings = FixtureBindings {
                secret_ref: secret_ref.clone(),
                tenant: tenant_node(),
                history: history.clone(),
                owner_resolver: owners.resolver(history),
            };
            let refresh = CustodyRefreshDispatch::new(
                bindings.clone(),
                token_store.clone(),
                FixtureKeyPolicy,
                envelope(),
                envelope(),
                history.clone(),
                trogon_secrets_service::broker_material::SecretStoreTokenSetRotation::new(token_store.clone()),
                profile.clone(),
                ProviderGrantEffects::new(provider, SystemTime::now),
                SystemClock,
                StoreTokenSetCandidate::new(token_store.clone(), envelope()),
            )
            .with_operation_writer(stores.custody.clone());
            let material = AdmittedOAuthMaterial::new(
                StoredOAuthMaterial::new(
                    bindings,
                    token_store,
                    FixtureKeyPolicy,
                    envelope(),
                    recipients.clone(),
                    reply_sealer.clone(),
                    SystemClock,
                    ValidityPolicy::new(
                        Duration::from_secs(3600),
                        match target {
                            FixtureTarget::ChatGpt => Duration::from_secs(30),
                            FixtureTarget::OpenRouter => Duration::ZERO,
                        },
                    ),
                ),
                refresh,
            );

            let acquisition_store = stores.acquisition.clone();
            let accepted = Arc::new(Mutex::new(HashMap::new()));
            let custody = CustodyRuntime::new(
                stores.custody.clone(),
                FixtureCustodyAdmission {
                    grants: active_grants.clone(),
                    history: history.clone(),
                    secret_ref: secret_ref.clone(),
                    accepted: Arc::clone(&accepted),
                    recipients: recipients.clone(),
                },
                material,
                FixtureKeyPolicy,
            );
            let custody = CommittedCustody::new(acquisition_store.clone(), custody);
            let runtime = BrokerRuntime::new(
                acquisition_store,
                FixtureAdmission {
                    grants: active_grants.clone(),
                    connection: connection.clone(),
                    recipient: AcquisitionRecipient {
                        principal_id: MessageField::some(issued.principal_id.clone()),
                        registration_revision: issued.registration_revision,
                        recovery_fence: issued.recovery_fence,
                        reply_key_sha256: Sha256::digest(issued.reply_xkey.as_str().as_bytes()).to_vec(),
                    },
                    accepted: Arc::clone(&accepted),
                },
                custody,
                FixtureKeyPolicy,
                tenants.clone(),
                restore_fence.clone(),
            );
            let shutdown = CancellationToken::new();
            let server = tokio::spawn(broker_nats::serve(
                broker_client.clone(),
                Arc::new(runtime),
                AdmissionLimit::default(),
                shutdown.clone(),
            ));

            (shutdown, server)
        };
        let running = Some(start_broker(&stores, &history, &grants));
        Ok(Self {
            granted_authority,
            grants,
            secret_ref: reference,
            cleanup,
            // Drop the bootstrap store and administrator once scoped clients exist.
            _bao: openbao.container,
            executor,
            executor_xkey,
            service_xkey,
            executor_owner,
            registration,
            key_paused,
            jetstream,
            stores,
            history,
            launch: Box::new(start_broker),
            running,
        })
    }

    async fn stop(&mut self) {
        let (shutdown, server) = self.running.take().unwrap();
        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("Broker stops")
            .expect("Broker task")
            .expect("Broker serve");
    }

    async fn restart(&mut self) {
        self.stop().await;
        self.stores = BrokerStores::open(self.jetstream.clone(), BrokerStoreConfig::default())
            .await
            .expect("reopen broker stores after refresh");
        self.history =
            CredentialHistoryStore::open(self.jetstream.clone(), CredentialHistoryStoreConfig::new(parent()))
                .await
                .expect("reopen credential history after refresh");
        self.running = Some((self.launch)(&self.stores, &self.history, &self.grants));
    }

    async fn withdraw(&self) {
        self.executor_owner
            .withdraw(self.registration.registration_revision, self.registration.clone())
            .await
            .expect("withdraw executor");
    }
}

impl Drop for BrokerFixture {
    fn drop(&mut self) {
        if let Some((stop, task)) = self.running.take() {
            stop.cancel();
            task.abort();
        }
    }
}
