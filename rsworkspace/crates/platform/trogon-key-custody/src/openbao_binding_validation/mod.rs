//! OpenBao Transit implementation of the protected binding-validation seam.
//!
//! `RegistrationDispatch` authenticates the caller, checks the exact
//! registration revision and live admission, and claims the service KeyRef
//! before it calls this module. The adapter then verifies the authoritative
//! OpenBao access configuration, live backend identity, mount and key
//! capabilities, and completes an authenticated-data wrap/unwrap challenge.
//! Only then does it write the immutable validation receipt and owner-only
//! locator read-back records to protected custody storage.

mod credentials;
mod preflight;
mod records;
mod storage;

pub use credentials::{
    DEFAULT_OPENBAO_TOKEN_LEASE, OpenBaoAuthTransport, OpenBaoCredentialProvider, OpenBaoRegistrationCredential,
    OpenBaoRegistrationTokenError, OpenBaoRegistrationTokenSource, OpenBaoRegistrationTransport,
    OpenBaoRegistrationTransportError, StaticCertificateCredential, StaticJwtCredential,
    WorkloadIdentityCredentialProvider, WorkloadIdentityCredentialProviderError,
};
pub use preflight::PreflightError;
pub use records::ProtectedBindingRecordKey;
pub(crate) use records::{BindingLocatorRecord, RECORD_SCHEMA_VERSION};
pub use storage::{KvProtectedBindingRecords, KvProtectedBindingRecordsError, ProtectedBindingRecords};

#[cfg(any(test, feature = "test-support"))]
pub use storage::{InMemoryProtectedBindingRecords, InMemoryProtectedBindingRecordsError};

use std::convert::Infallible;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use buffa::Message as _;
use preflight::{HealthResponse, OpenBaoBackendIdentity, OpenBaoKeyFacts, TransitKeyResponse};
pub(crate) use preflight::{NamespacedHttp, Probe, classify_status};
use records::{BackendIdentityRecord, ValidationReceiptRecord, capability_values};
use reqwest::Url;
use trogon_decider_runtime::{CommandId, StreamRead};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, Dek, KeyAdmission, KeyBackendLifecycle, KeyBinding, KeyCapability,
    KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUseDenialReason, ResourceTypeId, TenantId, UnwrapDek, WrapDek,
};
use trogon_key_management_openbao::{
    AdapterError, ClientIdentity, ConfigError, ExecuteHttp, MountError, OpenBaoTransit,
};
use trogonai_proto::platform::key_custody::v1alpha1 as pb;
use zeroize::Zeroizing;

use crate::projection::{AdmissionView, AuthoritativeRegistrationReader, KeyCustodyProjection};
use crate::registration_dispatch::{
    AuthenticatedBindingValidation, AuthenticatedTenant, BindingValidation, BindingValidationRequest,
};
use crate::repository::{KeyCustodyRepository, LoadError};

const CHALLENGE_NAMESPACE: &str = "7c0f4b5e-2d9f-4f2f-9a1b-0b7e2a4c9d10";
const RECEIPT_NAMESPACE: &str = "b2e7c0a4-5f3d-4a1e-8c9b-6d2f0a7e4b31";
const VALIDATION_RESOURCE_TYPE: &str = "trogon.key-custody/binding-validation";

/// Owned authoritative registration facts needed to validate an OpenBao key.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenBaoRegistrationFacts {
    pub key_backend_id: String,
    pub revision: u64,
    pub tenant: Option<String>,
    pub lifecycle: pb::KeyBackendLifecycle,
    pub admission: pb::KeyBackendAdmission,
    pub access: pb::KeyBackendAccess,
}

/// Reads registration facts from the protected registration owner.
pub trait OpenBaoRegistrationSource: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn registration(
        &self,
        key_backend_id: &str,
    ) -> impl Future<Output = Result<Option<OpenBaoRegistrationFacts>, Self::Error>> + Send;
}

impl<S> OpenBaoRegistrationSource for KeyCustodyRepository<S>
where
    S: StreamRead<str> + Clone + Send + Sync + 'static,
{
    type Error = LoadError<<S as StreamRead<str>>::Error>;

    async fn registration(&self, key_backend_id: &str) -> Result<Option<OpenBaoRegistrationFacts>, Self::Error> {
        let loaded = self.load(key_backend_id).await?;
        let Some(registration) = loaded.state.registration() else {
            return Ok(None);
        };
        Ok(Some(OpenBaoRegistrationFacts {
            key_backend_id: registration.key_backend_id.value.clone(),
            revision: registration.revision.value,
            tenant: registration.tenant().map(str::to_owned),
            lifecycle: registration.lifecycle,
            admission: registration.admission,
            access: registration
                .configuration
                .access
                .as_option()
                .cloned()
                .unwrap_or_default(),
        }))
    }
}

/// Live registration admission used by the validation provider calls.
pub trait BindingAdmission: Send + Sync + 'static {
    fn authorize_binding(&self, key_backend_id: &str) -> impl Future<Output = Result<(), KeyOperationError>> + Send;

    /// Resolves the exact committed binding without consulting the provider.
    /// The default refuses read-back rather than treating an implementation
    /// gap as proof that no binding exists.
    fn committed_binding(
        &self,
        key_ref: &KeyRef,
    ) -> impl Future<Output = Result<Option<CommittedBinding>, KeyOperationError>> + Send {
        async move {
            let _ = key_ref;
            Ok(None)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedBinding {
    pub key_ref: String,
    pub key_backend_id: String,
    pub registration_revision: u64,
    pub tenant: String,
    pub purpose: String,
    pub validation_id: String,
}

impl<P, A> BindingAdmission for AdmissionView<P, A>
where
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
{
    async fn authorize_binding(&self, key_backend_id: &str) -> Result<(), KeyOperationError> {
        self.authorize_backend(key_backend_id).await
    }

    async fn committed_binding(&self, key_ref: &KeyRef) -> Result<Option<CommittedBinding>, KeyOperationError> {
        match self.routed_key(key_ref).await {
            Ok(routed) => Ok(Some(CommittedBinding {
                key_ref: routed.key_ref.as_str().to_owned(),
                key_backend_id: routed.key_backend_id,
                registration_revision: routed.registration_revision,
                tenant: routed.tenant.as_str().to_owned(),
                purpose: routed.purpose.as_str().to_owned(),
                validation_id: routed.validation_id,
            })),
            Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// Resolves the short-lived provider token for one registration's access
/// profile. The implementation remains with the deployment's workload
/// identity and credential owner.
pub trait OpenBaoTokenSource: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Identifies whether this credential is intended for registration
    /// validation or for the use-only data plane. Production composition
    /// supplies distinct credentials for the two scopes.
    fn scope(&self) -> OpenBaoTokenScope {
        OpenBaoTokenScope::Unspecified
    }

    fn token(
        &self,
        access: &pb::OpenBaoTransitAccess,
    ) -> impl Future<Output = Result<Zeroizing<String>, Self::Error>> + Send;

    /// Returns the certificate identity bound to the token's login, when the
    /// deployment uses mutual TLS to reach the provider.
    fn token_and_identity(
        &self,
        access: &pb::OpenBaoTransitAccess,
    ) -> impl Future<Output = Result<(Zeroizing<String>, Option<ClientIdentity>), Self::Error>> + Send {
        async move { self.token(access).await.map(|token| (token, None)) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenBaoTokenScope {
    Unspecified,
    /// Registration validation. `OpenBaoTransitAccess` currently declares one
    /// authentication role, so a scope label alone does not create
    /// least-privilege credentials. Genuine separation requires deployment to
    /// supply a validation role/policy distinct from the data-plane role:
    /// validation may read health, mount config, and key metadata, plus
    /// encrypt/decrypt for the challenge; the data plane may only
    /// encrypt/decrypt the exact bound key. That second role and its auth
    /// mount are deployment inputs until the registration contract carries a
    /// validation auth profile.
    Validation,
    DataPlane,
}

#[derive(Clone)]
pub struct StaticOpenBaoToken {
    token: Zeroizing<String>,
}

impl StaticOpenBaoToken {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: Zeroizing::new(token.into()),
        }
    }
}

impl std::fmt::Debug for StaticOpenBaoToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("StaticOpenBaoToken([REDACTED])")
    }
}

impl OpenBaoTokenSource for StaticOpenBaoToken {
    type Error = Infallible;

    async fn token(&self, _access: &pb::OpenBaoTransitAccess) -> Result<Zeroizing<String>, Self::Error> {
        Ok(self.token.clone())
    }
}

/// OpenBao implementation of `BindingValidation`.
#[derive(Clone)]
pub struct OpenBaoBindingValidation<G, V, H, T, R> {
    registrations: G,
    admission: Arc<V>,
    http: H,
    tokens: T,
    timeout: Duration,
    records: R,
}

type ValidationResult<Output, G, H, T, R> = Result<
    Output,
    OpenBaoBindingValidationError<
        <G as OpenBaoRegistrationSource>::Error,
        <<H as OpenBaoAuthTransport>::Http as ExecuteHttp>::Error,
        <T as OpenBaoTokenSource>::Error,
        <R as ProtectedBindingRecords>::Error,
    >,
>;

impl<G, V, H, T, R> OpenBaoBindingValidation<G, V, H, T, R> {
    pub fn new(registrations: G, admission: V, http: H, tokens: T, timeout: Duration, records: R) -> Self {
        Self {
            registrations,
            admission: Arc::new(admission),
            http,
            tokens,
            timeout,
            records,
        }
    }
}

impl<G, V, H, T, R> OpenBaoBindingValidation<G, V, H, T, R>
where
    G: OpenBaoRegistrationSource,
    V: BindingAdmission,
    H: OpenBaoAuthTransport,
    T: OpenBaoTokenSource,
    R: ProtectedBindingRecords,
{
    fn registration_access(facts: &OpenBaoRegistrationFacts) -> ValidationResult<pb::OpenBaoTransitAccess, G, H, T, R> {
        match facts.access.provider.as_ref() {
            Some(pb::key_backend_access::Provider::OpenBaoTransit(access)) => Ok(access.as_ref().clone()),
            _ => Err(OpenBaoBindingValidationError::WrongProvider),
        }
    }

    fn key_path(locator: &pb::ProviderKeyLocator) -> ValidationResult<&str, G, H, T, R> {
        match locator.provider.as_ref() {
            Some(pb::provider_key_locator::Provider::OpenBaoTransit(locator)) => locator
                .key_path
                .as_option()
                .map(|path| path.value.as_str())
                .filter(|path| !path.is_empty())
                .ok_or(OpenBaoBindingValidationError::InvalidLocator),
            _ => Err(OpenBaoBindingValidationError::WrongLocator),
        }
    }

    fn authorize_facts(
        &self,
        request: &BindingValidationRequest<'_>,
        facts: &OpenBaoRegistrationFacts,
    ) -> ValidationResult<(), G, H, T, R> {
        if facts.key_backend_id != request.key_backend_id {
            return Err(OpenBaoBindingValidationError::NotFound);
        }
        if facts.tenant.as_deref() != Some(request.tenant.as_str()) {
            return Err(OpenBaoBindingValidationError::NotOwner);
        }
        if facts.revision != request.registration_revision {
            return Err(OpenBaoBindingValidationError::RevisionMismatch {
                expected: request.registration_revision,
                actual: facts.revision,
            });
        }
        if facts.lifecycle != pb::KeyBackendLifecycle::Active {
            return Err(OpenBaoBindingValidationError::NotActive);
        }
        if facts.admission != pb::KeyBackendAdmission::Enabled {
            return Err(OpenBaoBindingValidationError::Paused);
        }
        if request.required_capabilities.is_empty()
            || request
                .required_capabilities
                .iter()
                .any(|capability| *capability != KeyCapability::EnvelopeWrapping)
        {
            return Err(OpenBaoBindingValidationError::UnsupportedCapability);
        }
        Ok(())
    }

    async fn load_authorized(
        &self,
        request: &BindingValidationRequest<'_>,
    ) -> ValidationResult<OpenBaoRegistrationFacts, G, H, T, R> {
        let facts = self
            .registrations
            .registration(request.key_backend_id)
            .await
            .map_err(OpenBaoBindingValidationError::Registration)?
            .ok_or(OpenBaoBindingValidationError::NotFound)?;
        self.authorize_facts(request, &facts)?;
        self.admission
            .authorize_binding(request.key_backend_id)
            .await
            .map_err(OpenBaoBindingValidationError::Admission)?;
        Ok(facts)
    }

    fn namespace_header(
        access: &pb::OpenBaoTransitAccess,
    ) -> ValidationResult<Option<reqwest::header::HeaderValue>, G, H, T, R> {
        access
            .namespace
            .as_option()
            .map(|namespace| {
                reqwest::header::HeaderValue::from_str(&namespace.value)
                    .map_err(|_| OpenBaoBindingValidationError::InvalidAccess)
            })
            .transpose()
    }

    async fn probe_json<ResponseBody: serde::de::DeserializeOwned>(
        &self,
        probe: &Probe<NamespacedHttp<H::Http>>,
        key_backend_id: &str,
        url: Url,
    ) -> ValidationResult<ResponseBody, G, H, T, R> {
        self.admission
            .authorize_binding(key_backend_id)
            .await
            .map_err(OpenBaoBindingValidationError::Admission)?;
        let result = probe
            .get_json(url)
            .await
            .map_err(OpenBaoBindingValidationError::Probe)?;
        self.admission
            .authorize_binding(key_backend_id)
            .await
            .map_err(OpenBaoBindingValidationError::Admission)?;
        Ok(result)
    }

    async fn record_backend_identity(
        &self,
        key_backend_id: &str,
        identity: &OpenBaoBackendIdentity,
    ) -> ValidationResult<(), G, H, T, R> {
        let key = ProtectedBindingRecordKey::backend_identity(key_backend_id);
        let proposed = BackendIdentityRecord {
            schema_version: RECORD_SCHEMA_VERSION,
            key_backend_id: key_backend_id.to_owned(),
            cluster_id: identity.cluster_id.clone(),
            first_observed_version: identity.version.clone(),
        };
        match self
            .records
            .get(&key)
            .await
            .map_err(OpenBaoBindingValidationError::Records)?
        {
            Some(bytes) => {
                let existing: BackendIdentityRecord = decode_record(&bytes)?;
                if existing.schema_version != RECORD_SCHEMA_VERSION || existing.key_backend_id != key_backend_id {
                    return Err(OpenBaoBindingValidationInputError::RecordDecoding.into());
                }
                if existing.cluster_id != proposed.cluster_id {
                    return Err(OpenBaoBindingValidationError::BackendIdentityChanged);
                }
            }
            None => self
                .records
                .create(&key, encode_record(&proposed)?)
                .await
                .map_err(OpenBaoBindingValidationError::Records)?,
        }
        Ok(())
    }

    async fn record_locator(
        &self,
        request: &BindingValidationRequest<'_>,
        locator: Vec<u8>,
    ) -> ValidationResult<(), G, H, T, R> {
        let record = BindingLocatorRecord {
            schema_version: RECORD_SCHEMA_VERSION,
            key_ref: request.key_ref.as_str().to_owned(),
            key_backend_id: request.key_backend_id.to_owned(),
            tenant: request.tenant.as_str().to_owned(),
            purpose: request.purpose.as_str().to_owned(),
            locator,
        };
        self.records
            .create(
                &ProtectedBindingRecordKey::binding_locator(request.key_ref),
                encode_record(&record)?,
            )
            .await
            .map_err(OpenBaoBindingValidationError::Records)
    }
}

impl<G, V, H, T, R> BindingValidation for OpenBaoBindingValidation<G, V, H, T, R>
where
    G: OpenBaoRegistrationSource,
    V: BindingAdmission,
    H: OpenBaoAuthTransport,
    T: OpenBaoTokenSource,
    R: ProtectedBindingRecords,
{
    type Error = OpenBaoBindingValidationError<G::Error, <H::Http as ExecuteHttp>::Error, T::Error, R::Error>;

    async fn validate(
        &self,
        request: &BindingValidationRequest<'_>,
    ) -> Result<pb::KeyBindingValidationRef, Self::Error> {
        if self.tokens.scope() == OpenBaoTokenScope::DataPlane {
            return Err(Self::Error::WrongCredentialScope);
        }
        let facts = self.load_authorized(request).await?;
        let access = Self::registration_access(&facts)?;
        let mount = access
            .transit_mount
            .as_option()
            .map(|mount| mount.value.clone())
            .filter(|mount| !mount.is_empty())
            .ok_or(Self::Error::InvalidAccess)?;
        let key_path = Self::key_path(request.locator)?.to_owned();
        let namespace = Self::namespace_header(&access)?;
        let endpoint = access.endpoint.as_option().ok_or(Self::Error::InvalidAccess)?;
        let address = Url::parse(&endpoint.base_url).map_err(|_| Self::Error::InvalidAccess)?;
        let (token, identity) = self
            .tokens
            .token_and_identity(&access)
            .await
            .map_err(Self::Error::Token)?;
        let http = self
            .http
            .transport(&access, identity)
            .await
            .map_err(|error| Self::Error::Transport(Box::new(error)))?;
        let http = NamespacedHttp::new(http, namespace);

        let candidate = CandidateAdmission {
            inner: self.admission.clone(),
            key_ref: request.key_ref.clone(),
            key_backend_id: request.key_backend_id.to_owned(),
            tenant: request.tenant.clone(),
            purpose: request.purpose.clone(),
            capabilities: request.required_capabilities.to_vec(),
        };
        let mut transit = OpenBaoTransit::with_http(http.clone(), address, token.clone(), self.timeout, candidate)?;
        transit
            .bind_key(request.key_ref.clone(), mount.clone(), key_path.clone())
            .map_err(Self::Error::TransitConfig)?;

        let probe = Probe::new(http, token, self.timeout);
        let health_url = transit.api_url(&["sys", "health"]).map_err(Self::Error::Admission)?;
        let health = self
            .probe_json::<HealthResponse>(&probe, request.key_backend_id, health_url)
            .await?;
        let identity = preflight::backend_identity(health).map_err(Self::Error::Probe)?;

        self.admission
            .authorize_binding(request.key_backend_id)
            .await
            .map_err(Self::Error::Admission)?;
        transit.validate_mount(&mount).await.map_err(Self::Error::Mount)?;
        self.admission
            .authorize_binding(request.key_backend_id)
            .await
            .map_err(Self::Error::Admission)?;

        let key_url = transit
            .api_url(&[&mount, "keys", &key_path])
            .map_err(Self::Error::Admission)?;
        let key = self
            .probe_json::<TransitKeyResponse>(&probe, request.key_backend_id, key_url)
            .await?;
        let key = preflight::key_facts(key, &key_path).map_err(Self::Error::Probe)?;

        let challenge_binding = challenge_binding(request, &access, &mount, &key_path)?;
        let mut challenge = Zeroizing::new([0_u8; 32]);
        getrandom::fill(&mut challenge[..]).map_err(|_| Self::Error::Entropy)?;
        let wrapped = transit
            .wrap_dek(request.key_ref, Dek::from_bytes(challenge.clone()), &challenge_binding)
            .await
            .map_err(Self::Error::Challenge)?;
        let opened = transit
            .unwrap_dek(request.key_ref, &wrapped, &challenge_binding)
            .await
            .map_err(Self::Error::Challenge)?;
        if opened.expose() != &*challenge {
            return Err(Self::Error::ChallengeMismatch);
        }

        self.admission
            .authorize_binding(request.key_backend_id)
            .await
            .map_err(Self::Error::Admission)?;
        self.record_backend_identity(request.key_backend_id, &identity).await?;
        self.record_locator(request, request.locator.encode_to_vec()).await?;

        let validation_id = receipt_id(
            request,
            &access,
            &mount,
            &key_path,
            &identity,
            &key,
            CompletedChallenge {
                binding: &challenge_binding,
                bytes: &challenge,
            },
        )?;
        let receipt = pb::KeyBindingValidationRef {
            validation_id: validation_id.clone(),
        };
        let record = ValidationReceiptRecord {
            schema_version: RECORD_SCHEMA_VERSION,
            validation_id,
            key_ref: request.key_ref.as_str().to_owned(),
            key_backend_id: request.key_backend_id.to_owned(),
            registration_revision: request.registration_revision,
            tenant: request.tenant.as_str().to_owned(),
            purpose: request.purpose.as_str().to_owned(),
            locator: request.locator.encode_to_vec(),
            required_capabilities: capability_values(request.required_capabilities),
            endpoint: access
                .endpoint
                .as_option()
                .map(|endpoint| endpoint.base_url.clone())
                .unwrap_or_default(),
            namespace: access.namespace.as_option().map(|namespace| namespace.value.clone()),
            transit_mount: mount,
            key_path,
            backend_cluster_id: identity.cluster_id,
            backend_version: identity.version,
            key_type: key.key_type,
            key_version: key.latest_version,
            challenge_binding: challenge_binding.canonical_bytes(),
        };
        self.records
            .create(
                &ProtectedBindingRecordKey::validation_receipt(&receipt.validation_id),
                encode_record(&record)?,
            )
            .await
            .map_err(Self::Error::Records)?;
        Ok(receipt)
    }

    async fn authenticate(
        &self,
        receipt: &pb::KeyBindingValidationRef,
        request: &BindingValidationRequest<'_>,
    ) -> Result<AuthenticatedBindingValidation, Self::Error> {
        if receipt.validation_id.is_empty() {
            return Err(Self::Error::UnknownReceipt);
        }
        let facts = self.load_authorized(request).await?;
        let access = Self::registration_access(&facts)?;
        let mount = access
            .transit_mount
            .as_option()
            .map(|mount| mount.value.as_str())
            .ok_or(Self::Error::InvalidAccess)?;
        let key_path = Self::key_path(request.locator)?;

        let stored = self
            .records
            .get(&ProtectedBindingRecordKey::validation_receipt(&receipt.validation_id))
            .await
            .map_err(Self::Error::Records)?
            .ok_or(Self::Error::UnknownReceipt)?;
        let record: ValidationReceiptRecord = decode_record(&stored)?;
        let expected_challenge = challenge_binding(request, &access, mount, key_path)?;
        let expected_endpoint = access
            .endpoint
            .as_option()
            .map(|endpoint| endpoint.base_url.as_str())
            .unwrap_or_default();
        let expected_namespace = access.namespace.as_option().map(|namespace| namespace.value.clone());
        if record.schema_version != RECORD_SCHEMA_VERSION
            || record.validation_id != receipt.validation_id
            || record.key_ref != request.key_ref.as_str()
            || record.key_backend_id != request.key_backend_id
            || record.registration_revision != request.registration_revision
            || record.tenant != request.tenant.as_str()
            || record.purpose != request.purpose.as_str()
            || record.locator != request.locator.encode_to_vec()
            || record.required_capabilities != capability_values(request.required_capabilities)
            || record.endpoint != expected_endpoint
            || record.namespace != expected_namespace
            || record.transit_mount != mount
            || record.key_path != key_path
            || record.challenge_binding != expected_challenge.canonical_bytes()
        {
            return Err(Self::Error::ReceiptMismatch);
        }

        let locator = self
            .records
            .get(&ProtectedBindingRecordKey::binding_locator(request.key_ref))
            .await
            .map_err(Self::Error::Records)?
            .ok_or(Self::Error::LocatorMismatch)?;
        let locator: BindingLocatorRecord = decode_record(&locator)?;
        if locator.schema_version != RECORD_SCHEMA_VERSION
            || locator.key_ref != request.key_ref.as_str()
            || locator.key_backend_id != request.key_backend_id
            || locator.tenant != request.tenant.as_str()
            || locator.purpose != request.purpose.as_str()
            || locator.locator != request.locator.encode_to_vec()
        {
            return Err(Self::Error::LocatorMismatch);
        }

        let identity = self
            .records
            .get(&ProtectedBindingRecordKey::backend_identity(request.key_backend_id))
            .await
            .map_err(Self::Error::Records)?
            .ok_or(Self::Error::ReceiptMismatch)?;
        let identity: BackendIdentityRecord = decode_record(&identity)?;
        if identity.schema_version != RECORD_SCHEMA_VERSION
            || identity.key_backend_id != request.key_backend_id
            || identity.cluster_id != record.backend_cluster_id
        {
            return Err(Self::Error::ReceiptMismatch);
        }

        let capabilities = record.capabilities().ok_or(Self::Error::ReceiptMismatch)?;
        if capabilities.is_empty() {
            return Err(Self::Error::ReceiptMismatch);
        }
        Ok(AuthenticatedBindingValidation::new(
            receipt.clone(),
            KeyState::Active,
            capabilities,
        ))
    }
}

/// The owner-visible join between a committed KeyRef and its provider
/// locator. The locator is returned only after the committed binding and the
/// protected record agree.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnerBindingReadBack {
    pub key_ref: String,
    pub key_backend_id: String,
    pub registration_revision: u64,
    pub tenant: String,
    pub purpose: String,
    pub locator: pb::ProviderKeyLocator,
}

/// The owner-visible proof that one exact binding passed live validation.
#[derive(Clone, Debug, PartialEq)]
pub struct BindingValidationReceipt {
    pub validation_id: String,
    pub key_ref: String,
    pub key_backend_id: String,
    pub registration_revision: u64,
    pub tenant: String,
    pub purpose: String,
    pub locator: pb::ProviderKeyLocator,
    pub backend_cluster_id: String,
    pub backend_version: String,
    pub key_type: String,
    pub key_version: u64,
}

impl<G, V, H, T, R> OpenBaoBindingValidation<G, V, H, T, R>
where
    V: BindingAdmission,
    R: ProtectedBindingRecords,
{
    /// Returns the immutable locator only to the tenant that owns the
    /// committed binding. A locator record without a committed KeyRef is a
    /// consistency failure, not a successful read.
    pub async fn read_back_binding(
        &self,
        caller: &AuthenticatedTenant,
        key_ref: &KeyRef,
    ) -> Result<Option<OwnerBindingReadBack>, OwnerLocatorError<R::Error>> {
        let Some(committed) = self
            .admission
            .committed_binding(key_ref)
            .await
            .map_err(OwnerLocatorError::Admission)?
        else {
            return Ok(None);
        };
        if committed.tenant != caller.tenant_id().as_str() {
            return Ok(None);
        }
        let bytes = self
            .records
            .get(&ProtectedBindingRecordKey::binding_locator(key_ref))
            .await
            .map_err(OwnerLocatorError::Store)?
            .ok_or(OwnerLocatorError::BindingMismatch)?;
        let record: BindingLocatorRecord = serde_json::from_slice(&bytes).map_err(|_| OwnerLocatorError::Malformed)?;
        if record.schema_version != RECORD_SCHEMA_VERSION
            || record.key_ref != committed.key_ref
            || record.key_backend_id != committed.key_backend_id
            || record.tenant != committed.tenant
            || record.purpose != committed.purpose
        {
            return Err(OwnerLocatorError::BindingMismatch);
        }
        let locator =
            pb::ProviderKeyLocator::decode_from_slice(&record.locator).map_err(|_| OwnerLocatorError::Malformed)?;
        Ok(Some(OwnerBindingReadBack {
            key_ref: committed.key_ref,
            key_backend_id: committed.key_backend_id,
            registration_revision: committed.registration_revision,
            tenant: committed.tenant,
            purpose: committed.purpose,
            locator,
        }))
    }

    /// Returns the immutable locator only to the tenant that owns the
    /// committed binding.
    pub async fn owner_locator(
        &self,
        caller: &AuthenticatedTenant,
        key_ref: &KeyRef,
    ) -> Result<Option<pb::ProviderKeyLocator>, OwnerLocatorError<R::Error>> {
        Ok(self
            .read_back_binding(caller, key_ref)
            .await?
            .map(|binding| binding.locator))
    }

    /// Reads a validation receipt only for the tenant that owns the
    /// committed binding. A receipt left by an uncommitted bind attempt is
    /// not exposed as a valid receipt.
    pub async fn read_receipt(
        &self,
        caller: &AuthenticatedTenant,
        receipt: &pb::KeyBindingValidationRef,
    ) -> Result<Option<BindingValidationReceipt>, ReceiptReadError<R::Error>> {
        if receipt.validation_id.is_empty() {
            return Ok(None);
        }
        let Some(bytes) = self
            .records
            .get(&ProtectedBindingRecordKey::validation_receipt(&receipt.validation_id))
            .await
            .map_err(ReceiptReadError::Store)?
        else {
            return Ok(None);
        };
        let record: ValidationReceiptRecord = decode_record(&bytes).map_err(|_| ReceiptReadError::Malformed)?;
        if record.schema_version != RECORD_SCHEMA_VERSION || record.validation_id != receipt.validation_id {
            return Err(ReceiptReadError::Malformed);
        }
        if record.tenant != caller.tenant_id().as_str() {
            return Ok(None);
        }
        let key_ref = KeyRef::new(record.key_ref.clone()).map_err(|_| ReceiptReadError::Malformed)?;
        let Some(committed) = self
            .admission
            .committed_binding(&key_ref)
            .await
            .map_err(ReceiptReadError::Admission)?
        else {
            return Ok(None);
        };
        if committed.validation_id != record.validation_id {
            return Ok(None);
        }
        if committed.key_ref != record.key_ref
            || committed.key_backend_id != record.key_backend_id
            || committed.tenant != record.tenant
            || committed.purpose != record.purpose
        {
            return Err(ReceiptReadError::BindingMismatch);
        }
        let locator =
            pb::ProviderKeyLocator::decode_from_slice(&record.locator).map_err(|_| ReceiptReadError::Malformed)?;
        Ok(Some(BindingValidationReceipt {
            validation_id: record.validation_id,
            key_ref: record.key_ref,
            key_backend_id: record.key_backend_id,
            registration_revision: record.registration_revision,
            tenant: record.tenant,
            purpose: record.purpose,
            locator,
            backend_cluster_id: record.backend_cluster_id,
            backend_version: record.backend_version,
            key_type: record.key_type,
            key_version: record.key_version,
        }))
    }
}

#[derive(Clone)]
struct CandidateAdmission<V> {
    inner: Arc<V>,
    key_ref: KeyRef,
    key_backend_id: String,
    tenant: TenantId,
    purpose: KeyPurpose,
    capabilities: Vec<KeyCapability>,
}

impl<V: BindingAdmission> trogon_key_management::KeyAdmissionView for CandidateAdmission<V> {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        if key != &self.key_ref {
            return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied));
        }
        self.inner.authorize_binding(&self.key_backend_id).await?;
        Ok(KeyBinding::new(
            self.key_ref.clone(),
            self.tenant.clone(),
            self.purpose.clone(),
            KeyState::Active,
            KeyAdmission::Enabled,
            KeyBackendLifecycle::Active,
            self.capabilities.clone(),
        ))
    }
}

fn challenge_binding(
    request: &BindingValidationRequest<'_>,
    access: &pb::OpenBaoTransitAccess,
    mount: &str,
    key_path: &str,
) -> Result<AuthenticatedBinding, OpenBaoBindingValidationInputError> {
    let mut canonical = Vec::new();
    append_field(&mut canonical, b"trogon/key-custody/openbao-binding-validation/v1")?;
    append_field(&mut canonical, request.key_ref.as_str().as_bytes())?;
    append_field(&mut canonical, request.key_backend_id.as_bytes())?;
    canonical.extend_from_slice(&request.registration_revision.to_be_bytes());
    append_field(&mut canonical, request.tenant.as_str().as_bytes())?;
    append_field(&mut canonical, request.purpose.as_str().as_bytes())?;
    append_field(&mut canonical, &request.locator.encode_to_vec())?;
    canonical.extend_from_slice(&(request.required_capabilities.len() as u32).to_be_bytes());
    for capability in request.required_capabilities {
        canonical.extend_from_slice(&capability_values(std::slice::from_ref(capability))[0].to_be_bytes());
    }
    append_field(
        &mut canonical,
        access
            .endpoint
            .as_option()
            .map(|endpoint| endpoint.base_url.as_bytes())
            .unwrap_or_default(),
    )?;
    match access.namespace.as_option() {
        Some(namespace) => {
            canonical.push(1);
            append_field(&mut canonical, namespace.value.as_bytes())?;
        }
        None => canonical.push(0),
    }
    append_field(&mut canonical, mount.as_bytes())?;
    append_field(&mut canonical, key_path.as_bytes())?;

    let namespace =
        CommandId::from_str(CHALLENGE_NAMESPACE).map_err(|_| OpenBaoBindingValidationInputError::Namespace)?;
    let fingerprint = CommandId::derive(&namespace.as_uuid(), &canonical);
    let resource_type = ResourceTypeId::new(VALIDATION_RESOURCE_TYPE)
        .map_err(|_| OpenBaoBindingValidationInputError::InvalidRequest)?;
    let resource = trogon_key_management::ResourceId::new(fingerprint.to_string())
        .map_err(|_| OpenBaoBindingValidationInputError::InvalidRequest)?;
    let version = BindingVersion::new(1).map_err(|_| OpenBaoBindingValidationInputError::InvalidRequest)?;
    Ok(AuthenticatedBinding::new(
        request.tenant.clone(),
        resource_type,
        resource,
        request.purpose.clone(),
        version,
    ))
}

struct CompletedChallenge<'a> {
    binding: &'a AuthenticatedBinding,
    bytes: &'a [u8; 32],
}

fn receipt_id(
    request: &BindingValidationRequest<'_>,
    access: &pb::OpenBaoTransitAccess,
    mount: &str,
    key_path: &str,
    identity: &OpenBaoBackendIdentity,
    key: &OpenBaoKeyFacts,
    challenge: CompletedChallenge<'_>,
) -> Result<String, OpenBaoBindingValidationInputError> {
    let mut canonical = Zeroizing::new(Vec::new());
    append_field(&mut canonical, b"trogon/key-custody/openbao-binding-receipt/v1")?;
    append_field(&mut canonical, &challenge.binding.canonical_bytes())?;
    append_field(&mut canonical, challenge.bytes)?;
    append_field(&mut canonical, request.key_ref.as_str().as_bytes())?;
    append_field(&mut canonical, request.key_backend_id.as_bytes())?;
    canonical.extend_from_slice(&request.registration_revision.to_be_bytes());
    append_field(&mut canonical, request.tenant.as_str().as_bytes())?;
    append_field(&mut canonical, request.purpose.as_str().as_bytes())?;
    append_field(&mut canonical, &request.locator.encode_to_vec())?;
    append_field(
        &mut canonical,
        access
            .endpoint
            .as_option()
            .map(|endpoint| endpoint.base_url.as_bytes())
            .unwrap_or_default(),
    )?;
    match access.namespace.as_option() {
        Some(namespace) => {
            canonical.push(1);
            append_field(&mut canonical, namespace.value.as_bytes())?;
        }
        None => canonical.push(0),
    }
    append_field(&mut canonical, mount.as_bytes())?;
    append_field(&mut canonical, key_path.as_bytes())?;
    append_field(&mut canonical, identity.cluster_id.as_bytes())?;
    append_field(&mut canonical, identity.version.as_bytes())?;
    append_field(&mut canonical, key.key_type.as_bytes())?;
    canonical.extend_from_slice(&key.latest_version.to_be_bytes());
    let namespace =
        CommandId::from_str(RECEIPT_NAMESPACE).map_err(|_| OpenBaoBindingValidationInputError::Namespace)?;
    Ok(format!("kbv1_{}", CommandId::derive(&namespace.as_uuid(), &canonical)))
}

fn append_field(bytes: &mut Vec<u8>, field: &[u8]) -> Result<(), OpenBaoBindingValidationInputError> {
    let length = u32::try_from(field.len()).map_err(|_| OpenBaoBindingValidationInputError::InvalidRequest)?;
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(field);
    Ok(())
}

fn encode_record(record: &impl serde::Serialize) -> Result<Vec<u8>, OpenBaoBindingValidationInputError> {
    serde_json::to_vec(record).map_err(|_| OpenBaoBindingValidationInputError::RecordEncoding)
}

fn decode_record<Record: serde::de::DeserializeOwned>(
    bytes: &[u8],
) -> Result<Record, OpenBaoBindingValidationInputError> {
    serde_json::from_slice(bytes).map_err(|_| OpenBaoBindingValidationInputError::RecordDecoding)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenBaoBindingValidationInputError {
    #[error("binding validation record encoding failed")]
    RecordEncoding,
    #[error("binding validation record decoding failed")]
    RecordDecoding,
    #[error("the validation namespace constant is invalid")]
    Namespace,
    #[error("the validation request is invalid")]
    InvalidRequest,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenBaoBindingValidationError<RegistrationError, HttpError, TokenError, RecordsError>
where
    RegistrationError: std::error::Error + 'static,
    HttpError: std::error::Error + 'static,
    TokenError: std::error::Error + 'static,
    RecordsError: std::error::Error + 'static,
{
    #[error("registration lookup failed: {0}")]
    Registration(#[source] RegistrationError),
    #[error("registration has not been registered")]
    NotFound,
    #[error("the authenticated caller is not the registration's tenant owner")]
    NotOwner,
    #[error("registration revision mismatch: expected {expected}, actual {actual}")]
    RevisionMismatch { expected: u64, actual: u64 },
    #[error("registration is not active")]
    NotActive,
    #[error("registration is paused")]
    Paused,
    #[error("registration is not an OpenBao Transit backend")]
    WrongProvider,
    #[error("registration has invalid OpenBao access configuration")]
    InvalidAccess,
    #[error("provider locator is not an OpenBao Transit key path")]
    WrongLocator,
    #[error("provider locator is invalid")]
    InvalidLocator,
    #[error("the requested key capability is unsupported")]
    UnsupportedCapability,
    #[error("registration admission failed: {0}")]
    Admission(KeyOperationError),
    #[error("OpenBao token resolution failed: {0}")]
    Token(#[source] TokenError),
    #[error("OpenBao registration transport could not be established")]
    Transport(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("OpenBao probe failed: {0}")]
    Probe(#[from] preflight::PreflightError<HttpError>),
    #[error("OpenBao mount validation failed: {0}")]
    Mount(#[from] MountError<HttpError>),
    #[error("Transit adapter configuration failed: {0}")]
    TransitConfig(#[from] ConfigError),
    #[error("OpenBao authenticated-data challenge failed: {0}")]
    Challenge(#[from] AdapterError<HttpError>),
    #[error("OpenBao authenticated-data challenge returned different key material")]
    ChallengeMismatch,
    #[error("OpenBao backend identity changed for this registration")]
    BackendIdentityChanged,
    #[error("protected binding record storage failed: {0}")]
    Records(#[source] RecordsError),
    #[error("binding validation input failed: {0}")]
    Input(#[from] OpenBaoBindingValidationInputError),
    #[error("a data-plane credential cannot be used for registration validation")]
    WrongCredentialScope,
    #[error("binding validation receipt is unknown")]
    UnknownReceipt,
    #[error("binding validation receipt does not match the exact binding")]
    ReceiptMismatch,
    #[error("binding locator record is missing or does not match the receipt")]
    LocatorMismatch,
    #[error("could not obtain entropy for the validation challenge")]
    Entropy,
}

/// The service-private locator record joined to its committed binding.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ServiceLocator {
    pub(crate) key_ref: String,
    pub(crate) key_backend_id: String,
    pub(crate) tenant: String,
    pub(crate) purpose: String,
    pub(crate) locator: pb::ProviderKeyLocator,
}

/// Reads the service-private locator record. Callers must join it to the
/// committed binding before using it; the record is not authority by itself.
pub(crate) async fn read_service_locator<R: ProtectedBindingRecords>(
    records: &R,
    key_ref: &KeyRef,
) -> Result<Option<ServiceLocator>, ServiceLocatorError<R::Error>> {
    let Some(bytes) = records
        .get(&ProtectedBindingRecordKey::binding_locator(key_ref))
        .await
        .map_err(ServiceLocatorError::Store)?
    else {
        return Ok(None);
    };
    let record: BindingLocatorRecord = decode_record(&bytes).map_err(|_| ServiceLocatorError::Malformed)?;
    if record.schema_version != RECORD_SCHEMA_VERSION || record.key_ref != key_ref.as_str() {
        return Err(ServiceLocatorError::Malformed);
    }
    let locator =
        pb::ProviderKeyLocator::decode_from_slice(&record.locator).map_err(|_| ServiceLocatorError::Malformed)?;
    Ok(Some(ServiceLocator {
        key_ref: record.key_ref,
        key_backend_id: record.key_backend_id,
        tenant: record.tenant,
        purpose: record.purpose,
        locator,
    }))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ServiceLocatorError<StoreError: std::error::Error + 'static> {
    #[error("protected locator read failed: {0}")]
    Store(#[source] StoreError),
    #[error("stored locator is malformed")]
    Malformed,
}

#[derive(Debug, thiserror::Error)]
pub enum OwnerLocatorError<StoreError: std::error::Error + 'static> {
    #[error("protected locator read failed: {0}")]
    Store(#[source] StoreError),
    #[error("committed binding lookup failed: {0}")]
    Admission(KeyOperationError),
    #[error("stored locator is malformed")]
    Malformed,
    #[error("the committed binding has no matching locator record")]
    BindingMismatch,
}

#[derive(Debug, thiserror::Error)]
pub enum ReceiptReadError<StoreError: std::error::Error + 'static> {
    #[error("protected receipt read failed: {0}")]
    Store(#[source] StoreError),
    #[error("committed binding lookup failed: {0}")]
    Admission(KeyOperationError),
    #[error("stored receipt is malformed")]
    Malformed,
    #[error("the committed binding does not match the receipt")]
    BindingMismatch,
}
