//! Live OpenBao key-state observation.
//!
//! A customer managed key's state is observed, not owned: the bound provider is
//! authoritative (ADR#0030 Decision 6). This adapter reads the committed
//! binding's authenticated Transit key metadata and records the observed state
//! through [`KeyStateReconciler`]. It never mutates provider state and never
//! writes an observation into the authoritative registration history.
//!
//! Observation timestamps are sampled before provider I/O and ordered by
//! [`ProjectedKeyStateObservation`], so an observation that started earlier
//! cannot overwrite a newer veto, and an equal-timestamp permissive state
//! cannot release one.

use std::num::NonZeroUsize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::{StatusCode, Url, header};
use trogon_key_management::{KeyAdmission, KeyBackendLifecycle, KeyOperationError, KeyRef, KeyUseDenialReason};
use trogon_key_management_openbao::{ExecuteHttp, transit_api_url};
use trogonai_proto::platform::key_custody::v1alpha1 as pb;

use crate::openbao_binding_validation::{
    self, NamespacedHttp, OpenBaoAuthTransport, OpenBaoRegistrationFacts, OpenBaoRegistrationSource, OpenBaoTokenScope,
    OpenBaoTokenSource, Probe, ProtectedBindingRecords, ServiceLocatorError, classify_status, read_service_locator,
};
use crate::projection::{
    AdmissionView, AuthoritativeRegistrationReader, KeyCustodyProjection, ObservedAt, ProjectedKeyState,
    ProjectedKeyStateObservation, RoutedKey,
};
use crate::reconciliation::{KeyStateReconciler, KeyStateReconciliationError};

pub type ObserverError<G, H, T, R> = OpenBaoKeyStateObservationError<
    <G as OpenBaoRegistrationSource>::Error,
    <<H as OpenBaoAuthTransport>::Http as ExecuteHttp>::Error,
    <T as OpenBaoTokenSource>::Error,
    <R as ProtectedBindingRecords>::Error,
>;

/// Bounds one observation pass.
///
/// A pass observes at most `max_keys_per_pass` KeyRefs and reports the rest as
/// deferred, so a caller can schedule repeated bounded passes without an
/// unbounded provider fan-out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyStateObservationSchedule {
    max_keys_per_pass: NonZeroUsize,
}

impl KeyStateObservationSchedule {
    pub fn new(max_keys_per_pass: usize) -> Result<Self, InvalidKeyStateObservationSchedule> {
        NonZeroUsize::new(max_keys_per_pass)
            .map(|max_keys_per_pass| Self { max_keys_per_pass })
            .ok_or(InvalidKeyStateObservationSchedule)
    }

    pub fn max_keys_per_pass(self) -> usize {
        self.max_keys_per_pass.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("key-state observation schedule must allow at least one key per pass")]
pub struct InvalidKeyStateObservationSchedule;

/// The outcome of one bounded observation pass.
#[derive(Debug)]
pub struct KeyStateObservationPass<E> {
    pub attempted: usize,
    pub deferred: usize,
    /// The last attempted KeyRef when more keys remain. Pass it back as
    /// `after` to resume without starving the tail of the enumeration.
    pub resume_after: Option<KeyRef>,
    pub observed: Vec<KeyStateObservationReport>,
    pub failures: Vec<KeyStateObservationFailure<E>>,
}

#[derive(Debug)]
pub struct KeyStateObservationFailure<E> {
    pub key_ref: KeyRef,
    pub error: E,
}

/// Supplies the instant an observation started.
pub trait ObservationTime: Send + Sync {
    fn observed_at(&self) -> Option<ObservedAt>;
}

/// Wall-clock observation time.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemObservationTime;

impl ObservationTime for SystemObservationTime {
    fn observed_at(&self) -> Option<ObservedAt> {
        let duration = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let seconds = i64::try_from(duration.as_secs()).ok()?;
        let nanos = i32::try_from(duration.subsec_nanos()).ok()?;
        ObservedAt::new(seconds, nanos)
    }
}

/// The state one live observation recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStateObservationReport {
    pub key_ref: KeyRef,
    pub key_backend_id: String,
    pub state: ProjectedKeyState,
    pub observed_at: ObservedAt,
}

/// Observes one committed OpenBao KeyRef and records its live provider state.
#[derive(Clone)]
pub struct OpenBaoKeyStateObserver<G, P, A, R, H, T, C = SystemObservationTime> {
    registrations: G,
    admission: AdmissionView<P, A>,
    reconciler: KeyStateReconciler<P, A>,
    records: R,
    http: H,
    tokens: T,
    timeout: Duration,
    clock: C,
}

impl<G, P, A, R, H, T> OpenBaoKeyStateObserver<G, P, A, R, H, T> {
    pub fn new(
        registrations: G,
        projection: P,
        authoritative: A,
        records: R,
        http: H,
        tokens: T,
        timeout: Duration,
    ) -> Self
    where
        P: Clone,
        A: Clone,
    {
        Self {
            registrations,
            admission: AdmissionView::new(projection.clone(), authoritative.clone()),
            reconciler: KeyStateReconciler::new(projection, authoritative),
            records,
            http,
            tokens,
            timeout,
            clock: SystemObservationTime,
        }
    }
}

impl<G, P, A, R, H, T, C> OpenBaoKeyStateObserver<G, P, A, R, H, T, C> {
    pub fn with_clock<C2>(self, clock: C2) -> OpenBaoKeyStateObserver<G, P, A, R, H, T, C2> {
        OpenBaoKeyStateObserver {
            registrations: self.registrations,
            admission: self.admission,
            reconciler: self.reconciler,
            records: self.records,
            http: self.http,
            tokens: self.tokens,
            timeout: self.timeout,
            clock,
        }
    }
}

impl<G, P, A, R, H, T, C> OpenBaoKeyStateObserver<G, P, A, R, H, T, C>
where
    G: OpenBaoRegistrationSource,
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
    R: ProtectedBindingRecords,
    H: OpenBaoAuthTransport,
    T: OpenBaoTokenSource,
    C: ObservationTime,
{
    /// Reads the live OpenBao key state for one committed KeyRef and records
    /// it. A paused or non-active registration is not polled.
    pub async fn observe(&self, key_ref: &KeyRef) -> Result<KeyStateObservationReport, ObserverError<G, H, T, R>> {
        // Sample before provider I/O so a slower earlier observation cannot
        // overwrite a veto recorded by a later one.
        let observed_at = self.clock.observed_at().ok_or(OpenBaoKeyStateObservationError::Clock)?;
        let routed = self.admission.routed_key(key_ref).await.map_err(|error| match error {
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied) => {
                OpenBaoKeyStateObservationError::NotCommitted
            }
            KeyOperationError::BindingMismatch => OpenBaoKeyStateObservationError::Conflict,
            error => OpenBaoKeyStateObservationError::Admission(error),
        })?;
        if routed.binding.lifecycle() != KeyBackendLifecycle::Active {
            return Err(OpenBaoKeyStateObservationError::NotActive);
        }
        if routed.binding.admission() != KeyAdmission::Enabled {
            return Err(OpenBaoKeyStateObservationError::Paused);
        }
        let facts = self
            .registrations
            .registration(&routed.key_backend_id)
            .await
            .map_err(OpenBaoKeyStateObservationError::Registration)?
            .ok_or(OpenBaoKeyStateObservationError::NotCommitted)?;
        let access = self.authorized_access(&routed, &facts)?;
        let key_path = self.committed_key_path(&routed, key_ref).await?;
        let state = self.observe_provider_state(&access, &key_path).await?;
        let observation = ProjectedKeyStateObservation::new(state, observed_at);
        self.reconciler.reconcile(key_ref, observation).await?;
        Ok(KeyStateObservationReport {
            key_ref: key_ref.clone(),
            key_backend_id: routed.key_backend_id,
            state,
            observed_at,
        })
    }

    /// Observes a bounded number of KeyRefs and reports the rest as deferred.
    ///
    /// A failure for one KeyRef does not abort the pass. The caller can retry
    /// failed references and schedule the deferred remainder on a later pass.
    /// KeyRefs must arrive in ascending order for `after` to resume the
    /// enumeration exactly.
    pub async fn observe_batch(
        &self,
        key_refs: impl IntoIterator<Item = KeyRef>,
        schedule: KeyStateObservationSchedule,
        after: Option<&KeyRef>,
    ) -> KeyStateObservationPass<ObserverError<G, H, T, R>> {
        let mut key_refs = key_refs
            .into_iter()
            .filter(|key_ref| after.is_none_or(|after| key_ref > after));
        let selected: Vec<KeyRef> = key_refs.by_ref().take(schedule.max_keys_per_pass()).collect();
        let deferred = key_refs.count();
        let resume_after = if deferred > 0 { selected.last().cloned() } else { None };
        let mut pass = KeyStateObservationPass {
            attempted: selected.len(),
            deferred,
            resume_after,
            observed: Vec::new(),
            failures: Vec::new(),
        };
        for key_ref in selected {
            match self.observe(&key_ref).await {
                Ok(report) => pass.observed.push(report),
                Err(error) => pass.failures.push(KeyStateObservationFailure { key_ref, error }),
            }
        }
        pass
    }

    fn authorized_access(
        &self,
        routed: &RoutedKey,
        facts: &OpenBaoRegistrationFacts,
    ) -> Result<pb::OpenBaoTransitAccess, ObserverError<G, H, T, R>> {
        if facts.key_backend_id != routed.key_backend_id
            || facts.tenant.as_deref() != Some(routed.tenant.as_str())
            || facts.revision != routed.registration_revision
        {
            return Err(OpenBaoKeyStateObservationError::Conflict);
        }
        if facts.lifecycle != pb::KeyBackendLifecycle::Active {
            return Err(OpenBaoKeyStateObservationError::NotActive);
        }
        if facts.admission != pb::KeyBackendAdmission::Enabled {
            return Err(OpenBaoKeyStateObservationError::Paused);
        }
        match facts.access.provider.as_ref() {
            Some(pb::key_backend_access::Provider::OpenBaoTransit(access)) => Ok(access.as_ref().clone()),
            _ => Err(OpenBaoKeyStateObservationError::WrongProvider),
        }
    }

    async fn committed_key_path(
        &self,
        routed: &RoutedKey,
        key_ref: &KeyRef,
    ) -> Result<String, ObserverError<G, H, T, R>> {
        let locator = read_service_locator(&self.records, key_ref)
            .await
            .map_err(|error| match error {
                ServiceLocatorError::Store(error) => OpenBaoKeyStateObservationError::Records(error),
                ServiceLocatorError::Malformed => OpenBaoKeyStateObservationError::LocatorMismatch,
            })?
            .ok_or(OpenBaoKeyStateObservationError::LocatorMismatch)?;
        if locator.key_ref != routed.key_ref.as_str()
            || locator.key_backend_id != routed.key_backend_id
            || locator.tenant != routed.tenant.as_str()
            || locator.purpose != routed.purpose.as_str()
        {
            return Err(OpenBaoKeyStateObservationError::LocatorMismatch);
        }
        match locator.locator.provider.as_ref() {
            Some(pb::provider_key_locator::Provider::OpenBaoTransit(locator)) => locator
                .key_path
                .as_option()
                .map(|path| path.value.clone())
                .filter(|path| !path.is_empty())
                .ok_or(OpenBaoKeyStateObservationError::WrongLocator),
            _ => Err(OpenBaoKeyStateObservationError::WrongLocator),
        }
    }

    async fn observe_provider_state(
        &self,
        access: &pb::OpenBaoTransitAccess,
        key_path: &str,
    ) -> Result<ProjectedKeyState, ObserverError<G, H, T, R>> {
        let endpoint = access
            .endpoint
            .as_option()
            .ok_or(OpenBaoKeyStateObservationError::InvalidAccess)?;
        let address = Url::parse(&endpoint.base_url).map_err(|_| OpenBaoKeyStateObservationError::InvalidAccess)?;
        let mount = access
            .transit_mount
            .as_option()
            .map(|mount| mount.value.clone())
            .filter(|mount| !mount.is_empty())
            .ok_or(OpenBaoKeyStateObservationError::InvalidAccess)?;
        let namespace = access
            .namespace
            .as_option()
            .map(|namespace| {
                header::HeaderValue::from_str(&namespace.value)
                    .map_err(|_| OpenBaoKeyStateObservationError::InvalidAccess)
            })
            .transpose()?;
        if self.tokens.scope() == OpenBaoTokenScope::DataPlane {
            return Err(OpenBaoKeyStateObservationError::WrongCredentialScope);
        }
        let (token, identity) = self
            .tokens
            .token_and_identity(access)
            .await
            .map_err(OpenBaoKeyStateObservationError::Token)?;
        let url = transit_api_url(&address, &[&mount, "keys", key_path])
            .map_err(OpenBaoKeyStateObservationError::Provider)?;
        let http = self
            .http
            .transport(access, identity)
            .await
            .map_err(|error| OpenBaoKeyStateObservationError::Transport(Box::new(error)))?;
        let probe = Probe::new(NamespacedHttp::new(http, namespace), token, self.timeout);
        match probe.get_json_allow_status::<TransitKeyMetadata>(url).await? {
            Ok(metadata) => metadata
                .data
                .observed_state(key_path)
                .ok_or(OpenBaoKeyStateObservationError::InvalidMetadata),
            // The customer revoked the platform's access. This is a
            // reversible provider-side veto, not proof of destruction.
            Err(StatusCode::FORBIDDEN) => Ok(ProjectedKeyState::Disabled),
            // The exact bound key path no longer exists. The locator was
            // validated when the binding was created, so this is the
            // provider's terminal state.
            Err(StatusCode::NOT_FOUND) => Ok(ProjectedKeyState::Destroyed),
            Err(status) => Err(OpenBaoKeyStateObservationError::Provider(classify_status(status))),
        }
    }
}

#[derive(Debug, serde::Deserialize)]
struct TransitKeyMetadata {
    data: TransitKeyMetadataData,
}

#[derive(Debug, serde::Deserialize)]
struct TransitKeyMetadataData {
    name: String,
    #[serde(rename = "type")]
    key_type: String,
    #[serde(default)]
    supports_encryption: Option<bool>,
    #[serde(default)]
    supports_decryption: Option<bool>,
    #[serde(default)]
    derived: bool,
    #[serde(default)]
    latest_version: u64,
    #[serde(default)]
    min_decryption_version: u64,
    #[serde(default)]
    min_encryption_version: u64,
    #[serde(default)]
    soft_deleted: bool,
}

impl TransitKeyMetadataData {
    /// Maps authenticated OpenBao metadata to the platform's observed state.
    ///
    /// OpenBao soft-delete is the documented reversible per-key kill switch,
    /// so it maps to `Disabled`, not `Destroyed`. A key that can no longer
    /// encrypt but can still decrypt maps to `DecryptOnly`. Shapes the
    /// five-state model cannot represent fail closed to `Disabled`.
    fn observed_state(&self, expected_name: &str) -> Option<ProjectedKeyState> {
        if self.name != expected_name || self.key_type != "aes256-gcm96" || self.derived || self.latest_version == 0 {
            return None;
        }
        if self.soft_deleted {
            return Some(ProjectedKeyState::Disabled);
        }
        let can_wrap = self.supports_encryption != Some(false)
            && (self.min_encryption_version == 0 || self.min_encryption_version <= self.latest_version);
        let can_unwrap = self.supports_decryption != Some(false)
            && (self.min_decryption_version == 0 || self.min_decryption_version <= self.latest_version);
        Some(match (can_wrap, can_unwrap) {
            (true, true) => ProjectedKeyState::Active,
            (false, true) => ProjectedKeyState::DecryptOnly,
            _ => ProjectedKeyState::Disabled,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OpenBaoKeyStateObservationError<RegistrationError, HttpError, TokenError, RecordsError>
where
    RegistrationError: std::error::Error + 'static,
    HttpError: std::error::Error + 'static,
    TokenError: std::error::Error + 'static,
    RecordsError: std::error::Error + 'static,
{
    #[error("the observation clock is unavailable")]
    Clock,
    #[error("the key reference is not committed")]
    NotCommitted,
    #[error("the projected binding does not match the committed registration")]
    Conflict,
    #[error("key admission failed: {0}")]
    Admission(KeyOperationError),
    #[error("the registration is not active")]
    NotActive,
    #[error("the registration is paused")]
    Paused,
    #[error("registration lookup failed: {0}")]
    Registration(#[source] RegistrationError),
    #[error("the registration is not an OpenBao Transit backend")]
    WrongProvider,
    #[error("the registration has invalid OpenBao access configuration")]
    InvalidAccess,
    #[error("OpenBao token resolution failed: {0}")]
    Token(#[source] TokenError),
    #[error("a data-plane credential cannot be used for key-state observation")]
    WrongCredentialScope,
    #[error("OpenBao registration transport could not be established")]
    Transport(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("protected locator read failed: {0}")]
    Records(#[source] RecordsError),
    #[error("the committed binding has no matching locator record")]
    LocatorMismatch,
    #[error("the provider locator is not an OpenBao Transit key path")]
    WrongLocator,
    #[error("OpenBao metadata probe failed: {0}")]
    Probe(#[from] openbao_binding_validation::PreflightError<HttpError>),
    #[error("provider rejected key-state observation: {0}")]
    Provider(KeyOperationError),
    #[error("provider returned invalid key metadata")]
    InvalidMetadata,
    #[error(transparent)]
    Reconcile(#[from] KeyStateReconciliationError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        BindExternalKeyCommand, PauseKeyBackendCommand, RegisterKeyBackendCommand, RetireKeyBackendCommand,
        ValidateKeyBackendCommand,
    };
    use crate::openbao_binding_validation::{
        BindingLocatorRecord, InMemoryProtectedBindingRecords, ProtectedBindingRecordKey, RECORD_SCHEMA_VERSION,
    };
    use crate::repository::apply_events;
    use crate::test_support::{
        binding_validation, connected_validation, openbao_access, openbao_locator, tenant_configuration,
    };
    use crate::{InMemoryProjection, KeyCustodyRepository, RepositoryRegistrationReader, StaticOpenBaoToken};
    use buffa::{Message as _, MessageField};
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use trogon_decider_runtime::InMemoryStore;
    use trogon_key_management_openbao::no_redirect_client;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KEY_REF: &str = "key-ref-1";
    const KEY_PATH: &str = "customer-key";

    #[derive(Clone, Debug, Default)]
    struct ManualTime {
        now: Arc<Mutex<Option<ObservedAt>>>,
    }

    impl ManualTime {
        fn set(&self, seconds: i64) {
            *self.now.lock().expect("clock") = ObservedAt::new(seconds, 0);
        }
    }

    impl ObservationTime for ManualTime {
        fn observed_at(&self) -> Option<ObservedAt> {
            *self.now.lock().expect("clock")
        }
    }

    struct Fixture {
        repository: KeyCustodyRepository<InMemoryStore>,
        projection: InMemoryProjection,
        records: InMemoryProtectedBindingRecords,
        clock: ManualTime,
        key_ref: KeyRef,
    }

    async fn fixture(endpoint: &str) -> Fixture {
        let repository = KeyCustodyRepository::new(InMemoryStore::new());
        let projection = InMemoryProjection::new();
        let mut access = openbao_access();
        if let Some(pb::key_backend_access::Provider::OpenBaoTransit(openbao)) = access.provider.as_mut() {
            openbao.endpoint = MessageField::some(pb::OpenBaoEndpoint {
                base_url: endpoint.to_string(),
            });
            openbao.namespace = MessageField::some(pb::OpenBaoNamespace {
                value: "ns-1".to_string(),
            });
        }
        let mut configuration = tenant_configuration("tenant-a");
        configuration.access = MessageField::some(access);
        let register = RegisterKeyBackendCommand::new("backend-1", configuration).expect("register");
        let registered = repository.register(&register).await.expect("registered");
        apply_events(&projection, &registered.events)
            .await
            .expect("project registration");
        let validate = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("validate");
        let validated = repository
            .execute(&validate, registered.stream_position)
            .await
            .expect("validated");
        apply_events(&projection, &validated.events)
            .await
            .expect("project validation");

        let key_ref = KeyRef::new(KEY_REF).expect("key ref");
        let locator = openbao_locator();
        let bind = BindExternalKeyCommand::new(
            "backend-1",
            KEY_REF,
            "purpose-1",
            locator.clone(),
            vec![pb::KeyCapability::EnvelopeWrapping],
            binding_validation(),
        )
        .expect("bind");
        let bound = repository
            .execute(&bind, validated.stream_position)
            .await
            .expect("bound");
        apply_events(&projection, &bound.events).await.expect("project binding");

        let records = InMemoryProtectedBindingRecords::default();
        write_locator(&records, &key_ref, &locator, "tenant-a").await;
        Fixture {
            repository,
            projection,
            records,
            clock: ManualTime::default(),
            key_ref,
        }
    }

    async fn write_locator(
        records: &InMemoryProtectedBindingRecords,
        key_ref: &KeyRef,
        locator: &pb::ProviderKeyLocator,
        tenant: &str,
    ) {
        let record = BindingLocatorRecord {
            schema_version: RECORD_SCHEMA_VERSION,
            key_ref: key_ref.as_str().to_string(),
            key_backend_id: "backend-1".to_string(),
            tenant: tenant.to_string(),
            purpose: "purpose-1".to_string(),
            locator: locator.encode_to_vec(),
        };
        records
            .create(
                &ProtectedBindingRecordKey::binding_locator(key_ref),
                serde_json::to_vec(&record).expect("locator json"),
            )
            .await
            .expect("locator record");
    }

    async fn bind_additional_key(fixture: &Fixture, key_ref: &str) {
        let position = fixture
            .repository
            .load("backend-1")
            .await
            .expect("load")
            .position
            .expect("position");
        let bind = BindExternalKeyCommand::new(
            "backend-1",
            key_ref,
            "purpose-1",
            openbao_locator(),
            vec![pb::KeyCapability::EnvelopeWrapping],
            binding_validation(),
        )
        .expect("bind");
        let bound = fixture.repository.execute(&bind, position).await.expect("bound");
        apply_events(&fixture.projection, &bound.events)
            .await
            .expect("project binding");
        let key_ref = KeyRef::new(key_ref).expect("key ref");
        write_locator(&fixture.records, &key_ref, &openbao_locator(), "tenant-a").await;
    }

    type TestObserver = OpenBaoKeyStateObserver<
        KeyCustodyRepository<InMemoryStore>,
        InMemoryProjection,
        RepositoryRegistrationReader<InMemoryStore>,
        InMemoryProtectedBindingRecords,
        reqwest::Client,
        StaticOpenBaoToken,
        ManualTime,
    >;

    fn observer(fixture: &Fixture) -> TestObserver {
        OpenBaoKeyStateObserver::new(
            fixture.repository.clone(),
            fixture.projection.clone(),
            RepositoryRegistrationReader::new(fixture.repository.clone()),
            fixture.records.clone(),
            no_redirect_client().expect("http client"),
            StaticOpenBaoToken::new("fixture-token"),
            Duration::from_secs(2),
        )
        .with_clock(fixture.clock.clone())
    }

    fn metadata(data: serde_json::Value) -> serde_json::Value {
        json!({ "data": data })
    }

    fn active_metadata() -> serde_json::Value {
        metadata(json!({
            "name": KEY_PATH,
            "type": "aes256-gcm96",
            "supports_encryption": true,
            "supports_decryption": true,
            "derived": false,
            "latest_version": 1,
            "min_decryption_version": 1,
            "min_encryption_version": 0,
            "soft_deleted": false
        }))
    }

    async fn mount_metadata(server: &MockServer, body: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path("/v1/transit/keys/customer-key"))
            .and(header("X-Vault-Token", "fixture-token"))
            .and(header("X-Vault-Namespace", "ns-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn projected_state(fixture: &Fixture) -> ProjectedKeyState {
        fixture
            .projection
            .binding(KEY_REF)
            .await
            .expect("binding")
            .expect("present")
            .state
    }

    #[tokio::test]
    async fn observes_active_key_metadata() {
        let server = MockServer::start().await;
        mount_metadata(&server, active_metadata()).await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);

        let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

        assert_eq!(report.state, ProjectedKeyState::Active);
        assert_eq!(report.observed_at, ObservedAt::new(10, 0).expect("time"));
        assert_eq!(report.key_backend_id, "backend-1");
        assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Active);
    }

    #[tokio::test]
    async fn a_soft_deleted_key_is_a_veto_that_stale_and_tied_observations_cannot_release() {
        let server = MockServer::start().await;
        let mut deleted = active_metadata();
        deleted["data"]["soft_deleted"] = json!(true);
        mount_metadata(&server, deleted).await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);
        let report = observer(&fixture).observe(&fixture.key_ref).await.expect("soft delete");
        assert_eq!(report.state, ProjectedKeyState::Disabled);

        server.reset().await;
        mount_metadata(&server, active_metadata()).await;

        fixture.clock.set(9);
        observer(&fixture).observe(&fixture.key_ref).await.expect("stale");
        assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Disabled);

        fixture.clock.set(10);
        observer(&fixture).observe(&fixture.key_ref).await.expect("tied");
        assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Disabled);

        fixture.clock.set(11);
        let report = observer(&fixture).observe(&fixture.key_ref).await.expect("newer");
        assert_eq!(report.state, ProjectedKeyState::Active);
        assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Active);
    }

    #[tokio::test]
    async fn a_missing_key_is_observed_as_destroyed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/transit/keys/customer-key"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);

        let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

        assert_eq!(report.state, ProjectedKeyState::Destroyed);
    }

    #[tokio::test]
    async fn revoked_access_is_observed_as_a_reversible_veto() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/transit/keys/customer-key"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);

        let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

        assert_eq!(report.state, ProjectedKeyState::Disabled);
    }

    #[tokio::test]
    async fn a_key_that_cannot_encrypt_is_observed_as_decrypt_only() {
        for data in [
            json!({
                "name": KEY_PATH,
                "type": "aes256-gcm96",
                "supports_encryption": false,
                "supports_decryption": true,
                "latest_version": 1,
                "min_decryption_version": 1,
                "min_encryption_version": 0
            }),
            json!({
                "name": KEY_PATH,
                "type": "aes256-gcm96",
                "supports_encryption": true,
                "supports_decryption": true,
                "latest_version": 1,
                "min_decryption_version": 1,
                "min_encryption_version": 2
            }),
        ] {
            let server = MockServer::start().await;
            mount_metadata(&server, metadata(data)).await;
            let fixture = fixture(&server.uri()).await;
            fixture.clock.set(10);

            let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

            assert_eq!(report.state, ProjectedKeyState::DecryptOnly);
        }
    }

    #[tokio::test]
    async fn a_key_that_cannot_decrypt_fails_closed() {
        let server = MockServer::start().await;
        mount_metadata(
            &server,
            metadata(json!({
                "name": KEY_PATH,
                "type": "aes256-gcm96",
                "supports_encryption": true,
                "supports_decryption": true,
                "latest_version": 1,
                "min_decryption_version": 2,
                "min_encryption_version": 0
            })),
        )
        .await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);

        let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

        assert_eq!(report.state, ProjectedKeyState::Disabled);
    }

    #[tokio::test]
    async fn provider_failures_do_not_record_an_observation() {
        for (status, expected) in [
            (503, KeyOperationError::ProviderUnavailable),
            (429, KeyOperationError::ProviderThrottled),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/transit/keys/customer-key"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            let fixture = fixture(&server.uri()).await;
            fixture.clock.set(10);

            let error = observer(&fixture)
                .observe(&fixture.key_ref)
                .await
                .expect_err("provider failure");

            assert!(matches!(
                error,
                OpenBaoKeyStateObservationError::Provider(actual) if actual == expected
            ));
            assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Active);
        }
    }

    #[tokio::test]
    async fn invalid_metadata_does_not_record_an_observation() {
        let server = MockServer::start().await;
        let mut body = active_metadata();
        body["data"]["name"] = json!("other-key");
        mount_metadata(&server, body).await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);

        let error = observer(&fixture)
            .observe(&fixture.key_ref)
            .await
            .expect_err("invalid metadata");

        assert!(matches!(error, OpenBaoKeyStateObservationError::InvalidMetadata));
        assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Active);
    }

    #[tokio::test]
    async fn a_paused_registration_is_not_polled() {
        let server = MockServer::start().await;
        let fixture = fixture(&server.uri()).await;
        let position = fixture
            .repository
            .load("backend-1")
            .await
            .expect("load")
            .position
            .expect("position");
        let pause = PauseKeyBackendCommand::new("backend-1").expect("pause");
        let paused = fixture.repository.execute(&pause, position).await.expect("paused");
        apply_events(&fixture.projection, &paused.events)
            .await
            .expect("project pause");
        fixture.clock.set(10);

        let error = observer(&fixture).observe(&fixture.key_ref).await.expect_err("paused");

        assert!(matches!(error, OpenBaoKeyStateObservationError::Paused));
        assert!(server.received_requests().await.expect("requests").is_empty());
    }

    #[tokio::test]
    async fn a_retired_registration_is_not_polled() {
        let server = MockServer::start().await;
        let fixture = fixture(&server.uri()).await;
        let position = fixture
            .repository
            .load("backend-1")
            .await
            .expect("load")
            .position
            .expect("position");
        let retire = RetireKeyBackendCommand::new("backend-1").expect("retire");
        let retired = fixture.repository.execute(&retire, position).await.expect("retired");
        apply_events(&fixture.projection, &retired.events)
            .await
            .expect("project retirement");
        fixture.clock.set(10);

        let error = observer(&fixture).observe(&fixture.key_ref).await.expect_err("retired");

        assert!(matches!(error, OpenBaoKeyStateObservationError::NotActive));
        assert!(server.received_requests().await.expect("requests").is_empty());
    }

    #[tokio::test]
    async fn an_unbound_key_ref_is_refused_without_a_provider_call() {
        let server = MockServer::start().await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);
        let missing = KeyRef::new("missing").expect("key ref");

        let error = observer(&fixture).observe(&missing).await.expect_err("missing");

        assert!(matches!(error, OpenBaoKeyStateObservationError::NotCommitted));
        assert!(server.received_requests().await.expect("requests").is_empty());
    }

    #[tokio::test]
    async fn a_locator_record_that_does_not_match_the_committed_binding_is_refused() {
        let server = MockServer::start().await;
        let mut fixture = fixture(&server.uri()).await;
        let records = InMemoryProtectedBindingRecords::default();
        write_locator(&records, &fixture.key_ref, &openbao_locator(), "tenant-b").await;
        fixture.records = records;
        fixture.clock.set(10);

        let error = observer(&fixture)
            .observe(&fixture.key_ref)
            .await
            .expect_err("locator mismatch");

        assert!(matches!(error, OpenBaoKeyStateObservationError::LocatorMismatch));
        assert!(server.received_requests().await.expect("requests").is_empty());
    }

    #[tokio::test]
    async fn observation_uses_the_registered_base_path_and_namespace() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/proxy/team%20bao/v1/transit/keys/customer-key"))
            .and(header("X-Vault-Token", "fixture-token"))
            .and(header("X-Vault-Namespace", "ns-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(active_metadata()))
            .expect(1)
            .mount(&server)
            .await;
        let fixture = fixture(&format!("{}/proxy/team%20bao", server.uri())).await;
        fixture.clock.set(10);

        let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

        assert_eq!(report.state, ProjectedKeyState::Active);
    }

    #[derive(Clone)]
    struct AdvanceOnExecute {
        inner: reqwest::Client,
        clock: ManualTime,
        to: i64,
    }

    impl ExecuteHttp for AdvanceOnExecute {
        type Error = reqwest::Error;

        async fn execute(&self, request: reqwest::Request) -> Result<reqwest::Response, Self::Error> {
            self.clock.set(self.to);
            self.inner.execute(request).await
        }
    }

    #[tokio::test]
    async fn the_observation_timestamp_is_sampled_before_provider_io() {
        let server = MockServer::start().await;
        mount_metadata(&server, active_metadata()).await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(5);
        let observer = OpenBaoKeyStateObserver::new(
            fixture.repository.clone(),
            fixture.projection.clone(),
            RepositoryRegistrationReader::new(fixture.repository.clone()),
            fixture.records.clone(),
            AdvanceOnExecute {
                inner: no_redirect_client().expect("client"),
                clock: fixture.clock.clone(),
                to: 50,
            },
            StaticOpenBaoToken::new("fixture-token"),
            Duration::from_secs(2),
        )
        .with_clock(fixture.clock.clone());

        let report = observer.observe(&fixture.key_ref).await.expect("observe");

        assert_eq!(report.observed_at, ObservedAt::new(5, 0).expect("time"));
        assert_eq!(fixture.clock.observed_at(), ObservedAt::new(50, 0));
    }

    #[test]
    fn a_schedule_requires_at_least_one_key_per_pass() {
        assert!(KeyStateObservationSchedule::new(0).is_err());
        assert_eq!(
            KeyStateObservationSchedule::new(3)
                .expect("schedule")
                .max_keys_per_pass(),
            3
        );
    }

    #[tokio::test]
    async fn a_batch_observes_only_its_bound_and_defers_the_rest() {
        let server = MockServer::start().await;
        mount_metadata(&server, active_metadata()).await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);
        let schedule = KeyStateObservationSchedule::new(2).expect("schedule");
        let key_refs = vec![
            fixture.key_ref.clone(),
            fixture.key_ref.clone(),
            fixture.key_ref.clone(),
        ];

        let pass = observer(&fixture).observe_batch(key_refs, schedule, None).await;

        assert_eq!(pass.attempted, 2);
        assert_eq!(pass.deferred, 1);
        assert_eq!(pass.resume_after, Some(fixture.key_ref.clone()));
        assert_eq!(pass.observed.len(), 2);
        assert!(pass.failures.is_empty());
        assert_eq!(server.received_requests().await.expect("requests").len(), 2);
    }

    #[tokio::test]
    async fn a_batch_continues_after_a_key_failure() {
        let server = MockServer::start().await;
        mount_metadata(&server, active_metadata()).await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);
        let missing = KeyRef::new("missing").expect("key ref");
        let schedule = KeyStateObservationSchedule::new(2).expect("schedule");

        let pass = observer(&fixture)
            .observe_batch(vec![missing.clone(), fixture.key_ref.clone()], schedule, None)
            .await;

        assert_eq!(pass.attempted, 2);
        assert_eq!(pass.deferred, 0);
        assert_eq!(pass.observed.len(), 1);
        assert_eq!(pass.failures.len(), 1);
        assert_eq!(pass.failures[0].key_ref, missing);
        assert!(matches!(
            pass.failures[0].error,
            OpenBaoKeyStateObservationError::NotCommitted
        ));
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);
    }

    #[tokio::test]
    async fn a_batch_resumes_after_the_last_attempted_key() {
        let server = MockServer::start().await;
        mount_metadata(&server, active_metadata()).await;
        let fixture = fixture(&server.uri()).await;
        bind_additional_key(&fixture, "key-ref-2").await;
        bind_additional_key(&fixture, "key-ref-3").await;
        fixture.clock.set(10);
        let schedule = KeyStateObservationSchedule::new(2).expect("schedule");
        let key_refs = vec![
            KeyRef::new("key-ref-1").expect("key ref"),
            KeyRef::new("key-ref-2").expect("key ref"),
            KeyRef::new("key-ref-3").expect("key ref"),
        ];

        let first = observer(&fixture).observe_batch(key_refs.clone(), schedule, None).await;

        assert_eq!(first.attempted, 2);
        assert_eq!(first.deferred, 1);
        assert_eq!(first.resume_after, Some(KeyRef::new("key-ref-2").expect("key ref")));
        assert_eq!(first.observed.len(), 2);

        let second = observer(&fixture)
            .observe_batch(key_refs, schedule, first.resume_after.as_ref())
            .await;

        assert_eq!(second.attempted, 1);
        assert_eq!(second.deferred, 0);
        assert_eq!(second.resume_after, None);
        assert_eq!(second.observed.len(), 1);
        assert_eq!(second.observed[0].key_ref, KeyRef::new("key-ref-3").expect("key ref"));
        assert_eq!(server.received_requests().await.expect("requests").len(), 3);
    }
}
