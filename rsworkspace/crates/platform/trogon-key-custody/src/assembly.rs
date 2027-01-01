//! Production assembly for protected key-custody state.
//!
//! The assembly opens the two authoritative JetStream histories, their
//! snapshot buckets, the rebuildable admission projection, the durable
//! KeyRef claim bucket, and the service-private binding record bucket. It
//! wires those stores to admission, OpenBao binding validation, default-key
//! routing, and provider key routing. External authorities stay explicit:
//! the caller supplies the HTTP transport, the short-lived OpenBao token
//! source, and the registration-validation receipts.

use std::time::Duration;

use async_nats::jetstream::stream::StorageType;
use async_nats::jetstream::{self, kv};
use trogon_decider::{EventDecodeOutcome, EventPayloadError};
use trogon_decider_nats::{
    EnsureBucketError, JetStreamStore, KvConfigMismatchError, ProtectedHistoryError, StreamConfigMismatchError,
    StreamStoreError, SubjectScopeError, ensure_bucket, read_stream_range,
};
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_key_management::{KeyOperationError, KeyRef};
use trogon_key_management_openbao::ExecuteHttp;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use crate::default_key::DefaultKeyDispatch;
use crate::default_key::{
    AuthenticatedTenantAdmin, CommittedDefaultKey, DefaultKeyRepository, DefaultKeySubjectResolver,
    EnsureDefaultKeyStreamError, KEY_CUSTODY_DEFAULT_KEY_SNAPSHOT_BUCKET, KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX,
    SetDefaultKeyError, SetDefaultKeyRequest, TenantAdminResolutionError, ensure_default_key_stream,
    resolve_tenant_admin,
};
use crate::event_codec::KeyBackendEvent;
use crate::openbao_binding_validation::{
    self, KvProtectedBindingRecords, OpenBaoAuthTransport, OpenBaoBindingValidation, OpenBaoRegistrationSource,
    OpenBaoTokenScope, OpenBaoTokenSource, ProtectedBindingRecords, ServiceLocatorError,
};
use crate::openbao_key_state::{
    KeyStateObservationPass, KeyStateObservationReport, KeyStateObservationSchedule, OpenBaoKeyStateObservationError,
    OpenBaoKeyStateObserver,
};
use crate::projection::{
    AdmissionView, AuthoritativeRegistrationReader, KeyCustodyProjection, KvProjection, KvProjectionError,
    ProjectedKeyStateObservation,
};
use crate::reconciliation::{AuditedKeyRef, KeyRefEnumerationError, KeyStateReconciler, KeyStateReconciliationError};
use crate::registration_dispatch::{AuthenticatedTenant, RegistrationDispatch, ServiceKeyRefMinter};
use crate::repository::{KeyCustodyRepository, RepositoryRegistrationReader};
use crate::routing::{DefaultKeyRouter, OpenBaoKeyManagement};
use crate::subject::{
    EnsureKeyCustodyStreamError, KEY_CUSTODY_EVENT_SUBJECT_PREFIX, KEY_CUSTODY_PROJECTION_BUCKET,
    KEY_CUSTODY_SNAPSHOT_BUCKET, KeyCustodySubjectResolver, ensure_key_custody_stream,
};

mod constants;

pub use constants::{
    KEY_CUSTODY_BINDING_RECORDS_BUCKET, KEY_CUSTODY_KEY_REF_CLAIMS_BUCKET, KEY_CUSTODY_KEY_STATE_OBSERVATIONS_BUCKET,
};

/// Names for the non-authoritative and service-private KV buckets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyCustodyStoreConfig {
    pub registration_snapshots_bucket: String,
    pub default_key_snapshots_bucket: String,
    pub projection_bucket: String,
    pub key_state_observations_bucket: String,
    pub key_ref_claims_bucket: String,
    pub binding_records_bucket: String,
}

impl Default for KeyCustodyStoreConfig {
    fn default() -> Self {
        Self {
            registration_snapshots_bucket: KEY_CUSTODY_SNAPSHOT_BUCKET.to_string(),
            default_key_snapshots_bucket: KEY_CUSTODY_DEFAULT_KEY_SNAPSHOT_BUCKET.to_string(),
            projection_bucket: KEY_CUSTODY_PROJECTION_BUCKET.to_string(),
            key_state_observations_bucket: KEY_CUSTODY_KEY_STATE_OBSERVATIONS_BUCKET.to_string(),
            key_ref_claims_bucket: KEY_CUSTODY_KEY_REF_CLAIMS_BUCKET.to_string(),
            binding_records_bucket: KEY_CUSTODY_BINDING_RECORDS_BUCKET.to_string(),
        }
    }
}

fn bucket_config(bucket: String) -> kv::Config {
    kv::Config {
        bucket,
        history: 1,
        ..Default::default()
    }
}

async fn open_durable_bucket(js: &jetstream::Context, config: kv::Config) -> Result<kv::Store, KeyCustodyStoreError> {
    let bucket = config.bucket.clone();
    let store = ensure_bucket(js, config).await?;
    let stream = &store.stream.cached_info().config;
    if stream.storage != StorageType::File || !stream.max_age.is_zero() {
        return Err(KeyCustodyStoreError::BucketNotDurable { bucket });
    }
    Ok(store)
}

/// The JetStream-backed stores the custody service owns.
#[derive(Clone)]
pub struct KeyCustodyStores {
    pub registration: KeyCustodyRepository<RegistrationStore>,
    pub default_keys: DefaultKeyRepository<DefaultKeyStore>,
    pub projection: KvProjection,
    pub key_state_observations: kv::Store,
    pub claims: crate::registration_dispatch::KvKeyRefClaims,
    pub binding_records: KvProtectedBindingRecords,
}

impl KeyCustodyStores {
    /// Opens or creates every store. Both authoritative histories must
    /// preserve their events; the projection remains rebuildable, observed
    /// key state has its own durable bucket, and claims and binding records
    /// stay service-private.
    pub async fn open(js: jetstream::Context, config: KeyCustodyStoreConfig) -> Result<Self, KeyCustodyStoreError> {
        if config.projection_bucket == config.key_state_observations_bucket {
            return Err(KeyCustodyStoreError::ObservationBucketAliasesIndex {
                bucket: config.projection_bucket,
            });
        }
        let registration_stream = ensure_key_custody_stream(&js).await?;
        let default_key_stream = ensure_default_key_stream(&js).await?;
        let registration_snapshots =
            open_durable_bucket(&js, bucket_config(config.registration_snapshots_bucket)).await?;
        let default_key_snapshots =
            open_durable_bucket(&js, bucket_config(config.default_key_snapshots_bucket)).await?;
        let projection_index = open_durable_bucket(&js, bucket_config(config.projection_bucket)).await?;
        let key_state_observations =
            open_durable_bucket(&js, bucket_config(config.key_state_observations_bucket)).await?;
        let projection = KvProjection::with_observation_store(projection_index, key_state_observations.clone());
        let claims = crate::registration_dispatch::KvKeyRefClaims::new(
            open_durable_bucket(&js, bucket_config(config.key_ref_claims_bucket)).await?,
        );
        let binding_records = KvProtectedBindingRecords::new(
            open_durable_bucket(&js, bucket_config(config.binding_records_bucket)).await?,
        );

        let registration_store = JetStreamStore::builder(js.clone(), registration_stream, registration_snapshots)
            .with_subject_resolver(KeyCustodySubjectResolver::new(KEY_CUSTODY_EVENT_SUBJECT_PREFIX)?);
        let default_key_store = JetStreamStore::builder(js, default_key_stream, default_key_snapshots)
            .with_subject_resolver(DefaultKeySubjectResolver::new(KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX)?);

        Ok(Self {
            registration: KeyCustodyRepository::new(registration_store),
            default_keys: DefaultKeyRepository::new(default_key_store),
            projection,
            key_state_observations,
            claims,
            binding_records,
        })
    }

    /// Replays the authoritative registration history into one derived
    /// projection. The projection's create-only binding writes and observed
    /// key state survive replay, so this repairs a missing index entry after
    /// a crash without retargeting a route.
    pub async fn catch_up_projection_into(&self, projection: &KvProjection) -> Result<usize, ProjectionCatchUpError> {
        let stream = self.registration.store().events_stream();
        let tail = stream.get_info().await?.state.last_sequence;
        if tail == 0 {
            return Ok(0);
        }
        let events = read_stream_range(stream, 1, tail).await?;
        let mut applied = 0;
        for event in events {
            if let EventDecodeOutcome::Decoded(event) = event.decode::<KeyBackendEvent>()? {
                projection.apply(&event).await?;
                applied += 1;
            }
        }
        Ok(applied)
    }

    /// Replays the authoritative registration history into the assembly's
    /// derived projection.
    pub async fn catch_up_projection(&self) -> Result<usize, ProjectionCatchUpError> {
        self.catch_up_projection_into(&self.projection).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectionCatchUpError {
    #[error("failed to query registration stream info: {0}")]
    Info(#[from] async_nats::jetstream::stream::InfoError),
    #[error("failed to replay registration history: {0}")]
    Replay(#[from] StreamStoreError),
    #[error("failed to decode registration history: {0}")]
    Decode(#[from] EventPayloadError<buffa::DecodeError>),
    #[error("failed to apply registration history to the projection: {0}")]
    Apply(#[from] KvProjectionError),
}

#[derive(Debug, thiserror::Error)]
pub enum KeyCustodyStoreError {
    #[error(transparent)]
    RegistrationStream(#[from] EnsureKeyCustodyStreamError),
    #[error(transparent)]
    DefaultKeyStream(#[from] EnsureDefaultKeyStreamError),
    #[error(transparent)]
    Bucket(#[from] EnsureBucketError),
    #[error(transparent)]
    Subject(#[from] SubjectScopeError),
    #[error("KV bucket '{bucket}' must use durable file storage without expiry")]
    BucketNotDurable { bucket: String },
    #[error("key-state observation bucket '{bucket}' must be distinct from the rebuildable projection bucket")]
    ObservationBucketAliasesIndex { bucket: String },
    #[error("failed to attach to pre-provisioned stream '{stream}': {source}")]
    ReadStreamUnavailable {
        stream: String,
        #[source]
        source: async_nats::jetstream::context::GetStreamError,
    },
    #[error("pre-provisioned stream '{stream}' has an incompatible contract: {source}")]
    ReadStreamContract {
        stream: String,
        #[source]
        source: StreamConfigMismatchError,
    },
    #[error("pre-provisioned stream '{stream}' does not preserve its event history: {source}")]
    ReadStreamHistory {
        stream: String,
        #[source]
        source: ProtectedHistoryError,
    },
    #[error("failed to attach to pre-provisioned KV bucket '{bucket}': {source}")]
    ReadBucketUnavailable {
        bucket: String,
        #[source]
        source: async_nats::jetstream::context::KeyValueError,
    },
    #[error("pre-provisioned KV bucket '{bucket}' has an incompatible contract: {source}")]
    ReadBucketContract {
        bucket: String,
        #[source]
        source: KvConfigMismatchError,
    },
}

pub type RegistrationStore = JetStreamStore<KeyCustodySubjectResolver>;
pub type DefaultKeyStore = JetStreamStore<DefaultKeySubjectResolver>;
pub type CustodyAdmission = AdmissionView<KvProjection, RepositoryRegistrationReader<RegistrationStore>>;
pub type CustodyValidation<H, T> = OpenBaoBindingValidation<
    KeyCustodyRepository<RegistrationStore>,
    CustodyAdmission,
    H,
    T,
    KvProtectedBindingRecords,
>;
pub type CustodyKeyManagement<H, T> = OpenBaoKeyManagement<
    KvProjection,
    RepositoryRegistrationReader<RegistrationStore>,
    KeyCustodyRepository<RegistrationStore>,
    KvProtectedBindingRecords,
    H,
    T,
>;
pub type CustodyRegistrationDispatch<H, T> = RegistrationDispatch<
    RegistrationStore,
    KvProjection,
    RepositoryRegistrationReader<RegistrationStore>,
    ServiceKeyRefMinter,
    CustodyValidation<H, T>,
    crate::registration_dispatch::KvKeyRefClaims,
>;
pub type CustodyDefaultKeyDispatch = DefaultKeyDispatch<DefaultKeyStore, CustodyAdmission>;
pub type CustodyDefaultKeyRouter =
    DefaultKeyRouter<DefaultKeyStore, KvProjection, RepositoryRegistrationReader<RegistrationStore>>;
pub type CustodyReconciler = KeyStateReconciler<KvProjection, RepositoryRegistrationReader<RegistrationStore>>;
pub type CustodyKeyStateObserver<H, T> = OpenBaoKeyStateObserver<
    KeyCustodyRepository<RegistrationStore>,
    KvProjection,
    RepositoryRegistrationReader<RegistrationStore>,
    KvProtectedBindingRecords,
    H,
    T,
>;
pub type CustodyKeyStateObservationError<H, T> = OpenBaoKeyStateObservationError<
    <KeyCustodyRepository<RegistrationStore> as OpenBaoRegistrationSource>::Error,
    <<H as OpenBaoAuthTransport>::Http as ExecuteHttp>::Error,
    <T as OpenBaoTokenSource>::Error,
    <KvProtectedBindingRecords as ProtectedBindingRecords>::Error,
>;
pub type CustodyKeyStateObservationPass<H, T> = KeyStateObservationPass<CustodyKeyStateObservationError<H, T>>;
pub type CustodySetDefaultKeyError =
    SetDefaultKeyError<<DefaultKeyStore as StreamRead<str>>::Error, <DefaultKeyStore as StreamAppend<str>>::Error>;
pub type CustodyTenantAdminError = TenantAdminResolutionError<
    <RepositoryRegistrationReader<RegistrationStore> as AuthoritativeRegistrationReader>::Error,
>;

#[derive(Debug, thiserror::Error)]
pub enum AssemblySetDefaultKeyError {
    #[error("key admission failed: {0}")]
    Admission(KeyOperationError),
    #[error(transparent)]
    TenantAdmin(#[from] CustodyTenantAdminError),
    #[error(transparent)]
    DefaultKey(#[from] CustodySetDefaultKeyError),
}

/// The composed server-side KMS surface for one custody service instance.
#[derive(Clone)]
pub struct KeyCustodyAssembly<H, V, D = V> {
    stores: KeyCustodyStores,
    admission: CustodyAdmission,
    validation: CustodyValidation<H, V>,
    key_management: CustodyKeyManagement<H, D>,
    default_keys: CustodyDefaultKeyRouter,
    reconciler: CustodyReconciler,
    key_state_observer: CustodyKeyStateObserver<H, V>,
}

#[derive(Debug, thiserror::Error)]
pub enum ScopedKeyCustodyAssemblyError {
    #[error("the OpenBao token source has scope {actual:?}, expected {expected:?}")]
    TokenScope {
        expected: OpenBaoTokenScope,
        actual: OpenBaoTokenScope,
    },
    #[error(transparent)]
    Store(#[from] KeyCustodyStoreError),
}

impl<H, T> KeyCustodyAssembly<H, T>
where
    H: Clone,
    T: OpenBaoTokenSource + Clone,
{
    /// Opens the assembly with one token source for existing local compositions.
    pub async fn open(
        js: jetstream::Context,
        config: KeyCustodyStoreConfig,
        http: H,
        tokens: T,
        timeout: Duration,
    ) -> Result<Self, KeyCustodyStoreError> {
        Self::open_with_tokens(js, config, http, tokens.clone(), tokens, timeout).await
    }
}

impl<H, V, D> KeyCustodyAssembly<H, V, D>
where
    H: Clone,
    V: OpenBaoTokenSource + Clone,
    D: OpenBaoTokenSource + Clone,
{
    /// Opens custody with separate validation and data-plane token sources.
    /// Use `OpenBaoRegistrationTransport` to enforce registered TLS and egress
    /// policy for provider operations.
    pub async fn open_with_scoped_tokens(
        js: jetstream::Context,
        config: KeyCustodyStoreConfig,
        http: H,
        validation_tokens: V,
        data_plane_tokens: D,
        timeout: Duration,
    ) -> Result<Self, ScopedKeyCustodyAssemblyError> {
        for (actual, expected) in [
            (validation_tokens.scope(), OpenBaoTokenScope::Validation),
            (data_plane_tokens.scope(), OpenBaoTokenScope::DataPlane),
        ] {
            if actual != expected {
                return Err(ScopedKeyCustodyAssemblyError::TokenScope { expected, actual });
            }
        }
        Ok(Self::open_with_tokens(js, config, http, validation_tokens, data_plane_tokens, timeout).await?)
    }

    async fn open_with_tokens(
        js: jetstream::Context,
        config: KeyCustodyStoreConfig,
        http: H,
        validation_tokens: V,
        data_plane_tokens: D,
        timeout: Duration,
    ) -> Result<Self, KeyCustodyStoreError> {
        let stores = KeyCustodyStores::open(js, config).await?;
        let admission = AdmissionView::new(
            stores.projection.clone(),
            RepositoryRegistrationReader::new(stores.registration.clone()),
        );
        let validation = OpenBaoBindingValidation::new(
            stores.registration.clone(),
            admission.clone(),
            http.clone(),
            validation_tokens.clone(),
            timeout,
            stores.binding_records.clone(),
        );
        let key_state_observer = OpenBaoKeyStateObserver::new(
            stores.registration.clone(),
            stores.projection.clone(),
            RepositoryRegistrationReader::new(stores.registration.clone()),
            stores.binding_records.clone(),
            http.clone(),
            validation_tokens,
            timeout,
        );
        let key_management = OpenBaoKeyManagement::new(
            admission.clone(),
            stores.registration.clone(),
            stores.binding_records.clone(),
            http,
            data_plane_tokens,
            timeout,
        );
        let default_keys = DefaultKeyRouter::new(stores.default_keys.clone(), admission.clone());
        let reconciler = KeyStateReconciler::new(
            stores.projection.clone(),
            RepositoryRegistrationReader::new(stores.registration.clone()),
        );
        Ok(Self {
            stores,
            admission,
            validation,
            key_management,
            default_keys,
            reconciler,
            key_state_observer,
        })
    }

    pub fn stores(&self) -> &KeyCustodyStores {
        &self.stores
    }

    pub fn admission(&self) -> &CustodyAdmission {
        &self.admission
    }

    pub fn validation(&self) -> &CustodyValidation<H, V> {
        &self.validation
    }

    pub fn key_management(&self) -> &CustodyKeyManagement<H, D> {
        &self.key_management
    }

    pub fn default_keys(&self) -> &CustodyDefaultKeyRouter {
        &self.default_keys
    }

    pub fn reconciler(&self) -> &CustodyReconciler {
        &self.reconciler
    }

    pub fn key_state_observer(&self) -> &CustodyKeyStateObserver<H, V> {
        &self.key_state_observer
    }

    /// Repairs the rebuildable admission projection from the authoritative
    /// registration history.
    pub async fn catch_up_projection(&self) -> Result<usize, ProjectionCatchUpError> {
        self.stores.catch_up_projection().await
    }

    /// Builds the protected BindExternalKey dispatch over the same stores.
    pub fn registration_dispatch(&self) -> CustodyRegistrationDispatch<H, V> {
        RegistrationDispatch::new(
            self.stores.registration.clone(),
            self.admission.clone(),
            ServiceKeyRefMinter,
            self.validation.clone(),
            self.stores.claims.clone(),
        )
    }

    /// Builds the protected default-key dispatch over the same stores.
    pub fn default_key_dispatch(&self) -> CustodyDefaultKeyDispatch {
        DefaultKeyDispatch::new(self.stores.default_keys.clone(), self.admission.clone())
    }

    /// Resolves a tenant administrator from the authoritative registration
    /// owner rather than from a caller-supplied administrative claim.
    pub async fn resolve_tenant_admin(
        &self,
        caller: &AuthenticatedTenant,
        key_backend_id: &str,
    ) -> Result<AuthenticatedTenantAdmin, CustodyTenantAdminError> {
        resolve_tenant_admin(self.admission.authoritative(), caller, key_backend_id).await
    }

    /// Selects a default through the real admission and tenant-admin
    /// authorities. The caller supplies only its transport-authenticated
    /// tenant; the key's committed registration proves administration.
    pub async fn set_default_key(
        &self,
        caller: &AuthenticatedTenant,
        request: SetDefaultKeyRequest,
    ) -> Result<CommittedDefaultKey, AssemblySetDefaultKeyError> {
        let routed = self
            .admission
            .routed_key(&request.key_ref)
            .await
            .map_err(AssemblySetDefaultKeyError::Admission)?;
        let admin = self.resolve_tenant_admin(caller, &routed.key_backend_id).await?;
        Ok(self.default_key_dispatch().set_default_key(&admin, request).await?)
    }

    /// Records a timestamped provider observation for the committed binding.
    pub async fn reconcile_key_state(
        &self,
        key_ref: &KeyRef,
        observation: ProjectedKeyStateObservation,
    ) -> Result<(), KeyStateReconciliationError> {
        self.reconciler.reconcile(key_ref, observation).await
    }

    /// Observes one bound provider key state and records it through the
    /// protected projection.
    pub async fn observe_key_state(
        &self,
        key_ref: &KeyRef,
    ) -> Result<KeyStateObservationReport, CustodyKeyStateObservationError<H, V>>
    where
        H: OpenBaoAuthTransport,
    {
        self.key_state_observer.observe(key_ref).await
    }

    /// Enumerates the exact KeyRefs committed to one registration without
    /// consulting the rebuildable projection.
    pub async fn audited_key_refs(&self, key_backend_id: &str) -> Result<Vec<AuditedKeyRef>, KeyRefEnumerationError> {
        self.reconciler.enumerate_key_refs(key_backend_id).await
    }

    /// Runs one bounded observation pass over the registration's exact
    /// authoritative KeyRefs. The remainder is reported as deferred.
    ///
    /// Pass the previous pass's `resume_after` as `after` to continue through
    /// the enumeration without starving later KeyRefs.
    pub async fn observe_committed_key_states(
        &self,
        key_backend_id: &str,
        schedule: KeyStateObservationSchedule,
        after: Option<&KeyRef>,
    ) -> Result<CustodyKeyStateObservationPass<H, V>, KeyRefEnumerationError>
    where
        H: OpenBaoAuthTransport,
    {
        let key_refs = self.reconciler.enumerate_key_refs(key_backend_id).await?;
        Ok(self
            .key_state_observer
            .observe_batch(key_refs.into_iter().map(|key| key.key_ref), schedule, after)
            .await)
    }

    /// Returns the locator only to the tenant that owns the committed
    /// binding. A missing KeyRef or another tenant's KeyRef returns `None`,
    /// so the read does not become a cross-tenant oracle.
    pub async fn owner_locator(
        &self,
        caller: &AuthenticatedTenant,
        key_ref: &KeyRef,
    ) -> Result<
        Option<pb::ProviderKeyLocator>,
        OwnerLocatorReadError<<KvProtectedBindingRecords as ProtectedBindingRecords>::Error>,
    > {
        let routed = match self.admission.routed_key(key_ref).await {
            Ok(routed) => routed,
            Err(trogon_key_management::KeyOperationError::KeyUseDenied(
                trogon_key_management::KeyUseDenialReason::ProviderDenied,
            )) => return Ok(None),
            Err(error) => return Err(OwnerLocatorReadError::Admission(error)),
        };
        if &routed.tenant != caller.tenant_id() {
            return Ok(None);
        }
        let locator = openbao_binding_validation::read_service_locator(&self.stores.binding_records, key_ref)
            .await
            .map_err(|error| match error {
                ServiceLocatorError::Store(source) => OwnerLocatorReadError::Records(source),
                ServiceLocatorError::Malformed => OwnerLocatorReadError::Malformed,
            })?
            .ok_or(OwnerLocatorReadError::BindingMismatch)?;
        if locator.key_ref != routed.key_ref.as_str()
            || locator.key_backend_id != routed.key_backend_id
            || locator.tenant != routed.tenant.as_str()
            || locator.purpose != routed.purpose.as_str()
        {
            return Err(OwnerLocatorReadError::BindingMismatch);
        }
        Ok(Some(locator.locator))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OwnerLocatorReadError<RecordsError: std::error::Error + 'static> {
    #[error("key admission lookup failed: {0}")]
    Admission(trogon_key_management::KeyOperationError),
    #[error("protected locator read failed: {0}")]
    Records(#[source] RecordsError),
    #[error("stored locator is malformed")]
    Malformed,
    #[error("the committed binding has no matching locator record")]
    BindingMismatch,
}
