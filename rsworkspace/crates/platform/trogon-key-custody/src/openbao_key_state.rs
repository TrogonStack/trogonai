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
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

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
    pub fn new(max_keys_per_pass: usize) -> Result<Self, InvalidKeyStateObservationScheduleError> {
        NonZeroUsize::new(max_keys_per_pass)
            .map(|max_keys_per_pass| Self { max_keys_per_pass })
            .ok_or(InvalidKeyStateObservationScheduleError)
    }

    pub fn max_keys_per_pass(self) -> usize {
        self.max_keys_per_pass.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("key-state observation schedule must allow at least one key per pass")]
pub struct InvalidKeyStateObservationScheduleError;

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
mod tests;
