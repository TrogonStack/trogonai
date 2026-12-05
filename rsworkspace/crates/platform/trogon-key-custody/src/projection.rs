//! Rebuildable read model for binding lookup and admission.
//!
//! The registration event stream is the source of truth. This projection is a
//! derived index keyed by KeyRef, which the stream itself cannot answer
//! without scanning every registration. It can be rebuilt by replaying the
//! stream, and a stale or missing entry refuses key use.

use std::collections::BTreeMap;

use base64::Engine as _;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use trogon_key_management::{
    KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyOperationError, KeyPurpose,
    KeyRef, KeyState, KeyUsage, KeyUseDenialReason, TenantId,
};
use trogonai_proto::platform::key_custody::v1alpha1 as pb;

use crate::event_codec::KeyBackendEvent;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectedLifecycle {
    PendingValidation,
    Active,
    Retired,
}

impl From<pb::KeyBackendLifecycle> for ProjectedLifecycle {
    fn from(value: pb::KeyBackendLifecycle) -> Self {
        match value {
            pb::KeyBackendLifecycle::PendingValidation => Self::PendingValidation,
            pb::KeyBackendLifecycle::Active => Self::Active,
            pb::KeyBackendLifecycle::Retired => Self::Retired,
            pb::KeyBackendLifecycle::Unspecified => Self::Retired,
        }
    }
}

impl From<ProjectedLifecycle> for KeyBackendLifecycle {
    fn from(value: ProjectedLifecycle) -> Self {
        match value {
            ProjectedLifecycle::PendingValidation => Self::PendingValidation,
            ProjectedLifecycle::Active => Self::Active,
            ProjectedLifecycle::Retired => Self::Retired,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectedAdmission {
    Enabled,
    Paused,
}

impl From<pb::KeyBackendAdmission> for ProjectedAdmission {
    fn from(value: pb::KeyBackendAdmission) -> Self {
        match value {
            pb::KeyBackendAdmission::Enabled => Self::Enabled,
            // Unknown and unspecified values fail closed.
            pb::KeyBackendAdmission::Paused | pb::KeyBackendAdmission::Unspecified => Self::Paused,
        }
    }
}

impl From<ProjectedAdmission> for KeyAdmission {
    fn from(value: ProjectedAdmission) -> Self {
        match value {
            ProjectedAdmission::Enabled => Self::Enabled,
            ProjectedAdmission::Paused => Self::Paused,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectedKeyState {
    Active,
    DecryptOnly,
    Disabled,
    PendingDestruction,
    Destroyed,
}

impl From<ProjectedKeyState> for KeyState {
    fn from(value: ProjectedKeyState) -> Self {
        match value {
            ProjectedKeyState::Active => Self::Active,
            ProjectedKeyState::DecryptOnly => Self::DecryptOnly,
            ProjectedKeyState::Disabled => Self::Disabled,
            ProjectedKeyState::PendingDestruction => Self::PendingDestruction,
            ProjectedKeyState::Destroyed => Self::Destroyed,
        }
    }
}

impl ProjectedKeyState {
    /// True when this state grants no operation that `other` does not already
    /// grant. Used to keep an equal-timestamp observation from re-enabling
    /// release.
    fn is_no_more_permissive_than(self, other: Self) -> bool {
        let requested = KeyState::from(self);
        let current = KeyState::from(other);
        (!requested.permits(KeyUsage::Wrap) || current.permits(KeyUsage::Wrap))
            && (!requested.permits(KeyUsage::Unwrap) || current.permits(KeyUsage::Unwrap))
    }
}

/// When a provider key state was observed. The contract requires a positive
/// timestamp; ordering is by seconds then nanos.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ObservedAt {
    seconds: i64,
    nanos: i32,
}

impl ObservedAt {
    pub fn new(seconds: i64, nanos: i32) -> Option<Self> {
        if seconds <= 0 || !(0..1_000_000_000).contains(&nanos) {
            return None;
        }
        Some(Self { seconds, nanos })
    }

    pub fn seconds(self) -> i64 {
        self.seconds
    }

    pub fn nanos(self) -> i32 {
        self.nanos
    }
}

/// One observed provider key state. Observations are reconciliation input,
/// not authoritative events: the provider remains authoritative.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedKeyStateObservation {
    pub state: ProjectedKeyState,
    pub observed_at: ObservedAt,
}

impl ProjectedKeyStateObservation {
    pub fn new(state: ProjectedKeyState, observed_at: ObservedAt) -> Self {
        Self { state, observed_at }
    }

    /// Converts the wire observation, rejecting unspecified states and
    /// malformed timestamps rather than guessing.
    pub fn from_proto(observation: &pb::KeyStateObservation) -> Option<Self> {
        let state = match observation.state.as_known()? {
            pb::KeyState::Active => ProjectedKeyState::Active,
            pb::KeyState::DecryptOnly => ProjectedKeyState::DecryptOnly,
            pb::KeyState::Disabled => ProjectedKeyState::Disabled,
            pb::KeyState::PendingDestruction => ProjectedKeyState::PendingDestruction,
            pb::KeyState::Destroyed => ProjectedKeyState::Destroyed,
            pb::KeyState::Unspecified => return None,
        };
        let observed_at = observation.observed_at.as_option()?;
        Some(Self {
            state,
            observed_at: ObservedAt::new(observed_at.seconds, observed_at.nanos)?,
        })
    }

    /// A newer observation wins. At the same instant a more permissive state
    /// cannot replace a less permissive one, so a stale or tied observation
    /// cannot re-enable release.
    fn supersedes(&self, current: &Self) -> bool {
        match self.observed_at.cmp(&current.observed_at) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => self.state.is_no_more_permissive_than(current.state),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectedCapability {
    EnvelopeWrapping,
}

impl From<ProjectedCapability> for KeyCapability {
    fn from(value: ProjectedCapability) -> Self {
        match value {
            ProjectedCapability::EnvelopeWrapping => Self::EnvelopeWrapping,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedRegistration {
    pub key_backend_id: String,
    pub revision: u64,
    pub tenant: Option<String>,
    pub lifecycle: ProjectedLifecycle,
    pub admission: ProjectedAdmission,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedBinding {
    pub key_ref: String,
    pub key_backend_id: String,
    pub tenant: String,
    pub purpose: String,
    pub capabilities: Vec<ProjectedCapability>,
    pub state: ProjectedKeyState,
}

/// Derived state the admission view reads. Implementations may be in-memory
/// test doubles or durable projections; neither is authoritative.
pub trait KeyCustodyProjection: Send + Sync + 'static {
    type Error: std::error::Error + Send + Sync + 'static;

    fn apply(&self, event: &KeyBackendEvent) -> impl Future<Output = Result<(), Self::Error>> + Send;

    fn registration(
        &self,
        key_backend_id: &str,
    ) -> impl Future<Output = Result<Option<ProjectedRegistration>, Self::Error>> + Send;

    fn binding(&self, key_ref: &str) -> impl Future<Output = Result<Option<ProjectedBinding>, Self::Error>> + Send;

    /// Records an observed provider key state. This is reconciliation input,
    /// not a decider event: the provider remains authoritative.
    fn observe_key_state(
        &self,
        key_ref: &str,
        observation: ProjectedKeyStateObservation,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

#[derive(Debug, Default)]
struct ProjectionData {
    registrations: BTreeMap<String, ProjectedRegistration>,
    bindings: BTreeMap<String, ProjectedBinding>,
    observations: BTreeMap<String, ProjectedKeyStateObservation>,
}

#[derive(Clone, Debug, Default)]
pub struct InMemoryProjection {
    data: Arc<RwLock<ProjectionData>>,
}

impl InMemoryProjection {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mutates a projected binding to exercise continuity checks.
    #[cfg(any(test, feature = "test-support"))]
    pub fn update_binding_for_test(&self, key_ref: &str, update: impl FnOnce(&mut ProjectedBinding)) {
        if let Ok(mut data) = self.data.write()
            && let Some(binding) = data.bindings.get_mut(key_ref)
        {
            update(binding);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProjectionApplyError {
    #[error("event is missing its concrete case")]
    EventUnset,
    #[error("registration '{0}' is missing from the projection")]
    RegistrationNotFound(String),
    #[error("registration '{0}' has no tenant owner")]
    TenantUnowned(String),
    #[error("the projected key reference is already bound to different custody facts")]
    BindingConflict,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InMemoryProjectionError {
    #[error("projection lock is poisoned")]
    LockPoisoned,
    #[error(transparent)]
    Apply(#[from] ProjectionApplyError),
    #[error("binding '{0}' is missing from the projection")]
    MissingBinding(String),
}

impl KeyCustodyProjection for InMemoryProjection {
    type Error = InMemoryProjectionError;

    async fn apply(&self, event: &KeyBackendEvent) -> Result<(), Self::Error> {
        let mut data = self.data.write().map_err(|_| InMemoryProjectionError::LockPoisoned)?;
        let ProjectionData {
            registrations,
            bindings,
            observations: _,
        } = &mut *data;
        apply_event(registrations, bindings, event)?;
        Ok(())
    }

    async fn registration(&self, key_backend_id: &str) -> Result<Option<ProjectedRegistration>, Self::Error> {
        let data = self.data.read().map_err(|_| InMemoryProjectionError::LockPoisoned)?;
        Ok(data.registrations.get(key_backend_id).cloned())
    }

    async fn binding(&self, key_ref: &str) -> Result<Option<ProjectedBinding>, Self::Error> {
        let data = self.data.read().map_err(|_| InMemoryProjectionError::LockPoisoned)?;
        Ok(data
            .bindings
            .get(key_ref)
            .cloned()
            .map(|binding| merge_observation(binding, data.observations.get(key_ref))))
    }

    async fn observe_key_state(
        &self,
        key_ref: &str,
        observation: ProjectedKeyStateObservation,
    ) -> Result<(), Self::Error> {
        let mut data = self.data.write().map_err(|_| InMemoryProjectionError::LockPoisoned)?;
        if !data.bindings.contains_key(key_ref) {
            return Err(InMemoryProjectionError::MissingBinding(key_ref.to_string()));
        }
        match data.observations.get(key_ref) {
            Some(current) if !observation.supersedes(current) => {}
            _ => {
                data.observations.insert(key_ref.to_string(), observation);
            }
        }
        Ok(())
    }
}

fn merge_observation(
    mut binding: ProjectedBinding,
    observation: Option<&ProjectedKeyStateObservation>,
) -> ProjectedBinding {
    if let Some(observation) = observation {
        binding.state = observation.state;
    }
    binding
}

pub(crate) fn apply_event(
    registrations: &mut BTreeMap<String, ProjectedRegistration>,
    bindings: &mut BTreeMap<String, ProjectedBinding>,
    event: &KeyBackendEvent,
) -> Result<(), ProjectionApplyError> {
    let event = event.0.event.as_ref().ok_or(ProjectionApplyError::EventUnset)?;
    match event {
        pb::key_backend_event::Event::Registered(inner) => {
            let key_backend_id = inner
                .key_backend_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            let tenant = inner
                .configuration
                .as_option()
                .and_then(|configuration| configuration.owner.as_option())
                .and_then(|owner| owner.owner.as_ref())
                .and_then(|owner| match owner {
                    pb::key_backend_owner::Owner::Tenant(node) => Some(node.value.clone()),
                    pb::key_backend_owner::Owner::Platform(_) => None,
                });
            registrations.insert(
                key_backend_id.clone(),
                ProjectedRegistration {
                    key_backend_id,
                    revision: 1,
                    tenant,
                    lifecycle: ProjectedLifecycle::PendingValidation,
                    admission: ProjectedAdmission::Enabled,
                },
            );
        }
        pb::key_backend_event::Event::Validated(inner) => {
            let registration = registration_mut(registrations, &inner.key_backend_id)?;
            if let Some(revision) = inner
                .validation
                .as_option()
                .and_then(|validation| validation.revision.as_option())
            {
                registration.revision = revision.value;
            }
            registration.lifecycle = ProjectedLifecycle::Active;
        }
        pb::key_backend_event::Event::ValidationFailed(_) => {}
        pb::key_backend_event::Event::Paused(inner) => {
            registration_mut(registrations, &inner.key_backend_id)?.admission = ProjectedAdmission::Paused;
        }
        pb::key_backend_event::Event::Resumed(inner) => {
            registration_mut(registrations, &inner.key_backend_id)?.admission = ProjectedAdmission::Enabled;
        }
        pb::key_backend_event::Event::Retired(inner) => {
            registration_mut(registrations, &inner.key_backend_id)?.lifecycle = ProjectedLifecycle::Retired;
        }
        pb::key_backend_event::Event::ExternalKeyBound(inner) => {
            let key_backend_id = inner
                .key_backend_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            let registration = registrations
                .get(&key_backend_id)
                .ok_or_else(|| ProjectionApplyError::RegistrationNotFound(key_backend_id.clone()))?;
            let tenant = registration
                .tenant
                .clone()
                .ok_or_else(|| ProjectionApplyError::TenantUnowned(key_backend_id.clone()))?;
            let key_ref = inner
                .key_ref
                .as_option()
                .map(|key_ref| key_ref.value.clone())
                .unwrap_or_default();
            let purpose = inner
                .purpose
                .as_option()
                .map(|purpose| purpose.value.clone())
                .unwrap_or_default();
            let capabilities = inner
                .required_capabilities
                .iter()
                .filter_map(|capability| match capability.as_known() {
                    Some(pb::KeyCapability::EnvelopeWrapping) => Some(ProjectedCapability::EnvelopeWrapping),
                    _ => None,
                })
                .collect();
            let proposed = ProjectedBinding {
                key_ref: key_ref.clone(),
                key_backend_id,
                tenant,
                purpose,
                capabilities,
                state: ProjectedKeyState::Active,
            };
            match bindings.entry(key_ref) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(proposed);
                }
                std::collections::btree_map::Entry::Occupied(entry) => {
                    require_same_binding(entry.get(), &proposed)?;
                }
            }
        }
    }
    Ok(())
}

fn require_same_binding(current: &ProjectedBinding, proposed: &ProjectedBinding) -> Result<(), ProjectionApplyError> {
    if current.key_ref != proposed.key_ref
        || current.key_backend_id != proposed.key_backend_id
        || current.tenant != proposed.tenant
        || current.purpose != proposed.purpose
        || current.capabilities != proposed.capabilities
    {
        return Err(ProjectionApplyError::BindingConflict);
    }
    Ok(())
}

fn registration_mut<'a>(
    registrations: &'a mut BTreeMap<String, ProjectedRegistration>,
    key_backend_id: &buffa::MessageField<pb::KeyBackendId, buffa::Inline<pb::KeyBackendId>>,
) -> Result<&'a mut ProjectedRegistration, ProjectionApplyError> {
    let key_backend_id = key_backend_id
        .as_option()
        .map(|id| id.value.clone())
        .unwrap_or_default();
    registrations
        .get_mut(&key_backend_id)
        .ok_or(ProjectionApplyError::RegistrationNotFound(key_backend_id))
}

/// JetStream KV-backed projection. It is a derived index only; the
/// registration stream remains authoritative. Observed key states live in a
/// separate KV namespace so replaying or rebuilding the index cannot reset a
/// provider veto.
#[derive(Clone, Debug)]
pub struct KvProjection {
    store: async_nats::jetstream::kv::Store,
    observations: async_nats::jetstream::kv::Store,
}

impl KvProjection {
    /// Uses one store for both the rebuildable index and observed key state.
    ///
    /// This is a test convenience. Production assembly must use
    /// [`Self::with_observation_store`] so an index rebuild cannot drop a
    /// provider veto.
    pub fn new(store: async_nats::jetstream::kv::Store) -> Self {
        Self {
            store: store.clone(),
            observations: store,
        }
    }

    /// Uses a durable observation store distinct from the rebuildable index.
    pub fn with_observation_store(
        store: async_nats::jetstream::kv::Store,
        observations: async_nats::jetstream::kv::Store,
    ) -> Self {
        Self { store, observations }
    }

    /// The rebuildable registration/binding index store.
    pub fn index_store(&self) -> &async_nats::jetstream::kv::Store {
        &self.store
    }

    /// The durable observed key-state store.
    pub fn observation_store(&self) -> &async_nats::jetstream::kv::Store {
        &self.observations
    }

    fn registration_key(key_backend_id: &str) -> String {
        format!(
            "registration.{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key_backend_id.as_bytes())
        )
    }

    fn binding_key(key_ref: &str) -> String {
        format!(
            "binding.{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key_ref.as_bytes())
        )
    }

    fn observation_key(key_ref: &str) -> String {
        format!(
            "key-state.{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key_ref.as_bytes())
        )
    }

    async fn get_json_from<T: serde::de::DeserializeOwned>(
        store: &async_nats::jetstream::kv::Store,
        key: &str,
    ) -> Result<Option<T>, KvProjectionError> {
        let Some(bytes) = store.get(key).await? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>, KvProjectionError> {
        Self::get_json_from(&self.store, key).await
    }

    async fn put_json<T: Serialize>(&self, key: &str, value: &T) -> Result<(), KvProjectionError> {
        let bytes = serde_json::to_vec(value)?;
        self.store.put(key, bytes::Bytes::from(bytes)).await?;
        Ok(())
    }

    async fn load_registration(
        &self,
        key_backend_id: &str,
    ) -> Result<Option<ProjectedRegistration>, KvProjectionError> {
        self.get_json(&Self::registration_key(key_backend_id)).await
    }

    async fn load_binding(&self, key_ref: &str) -> Result<Option<ProjectedBinding>, KvProjectionError> {
        self.get_json(&Self::binding_key(key_ref)).await
    }

    async fn load_observation(&self, key_ref: &str) -> Result<Option<ProjectedKeyStateObservation>, KvProjectionError> {
        Self::get_json_from(&self.observations, &Self::observation_key(key_ref)).await
    }
}

async fn load_registration_into(
    projection: &KvProjection,
    registrations: &mut BTreeMap<String, ProjectedRegistration>,
    key_backend_id: &buffa::MessageField<pb::KeyBackendId, buffa::Inline<pb::KeyBackendId>>,
) -> Result<(), KvProjectionError> {
    let key_backend_id = key_backend_id
        .as_option()
        .map(|id| id.value.clone())
        .unwrap_or_default();
    if let Some(registration) = projection.load_registration(&key_backend_id).await? {
        registrations.insert(key_backend_id, registration);
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum KvProjectionError {
    #[error("projection KV read failed: {0}")]
    Get(#[from] async_nats::jetstream::kv::EntryError),
    #[error("projection KV write failed: {0}")]
    Put(#[from] async_nats::jetstream::kv::PutError),
    #[error("projection KV create failed: {0}")]
    Create(#[from] async_nats::jetstream::kv::CreateError),
    #[error("projection KV update failed: {0}")]
    Update(#[from] async_nats::jetstream::kv::UpdateError),
    #[error("projection JSON codec failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Apply(#[from] ProjectionApplyError),
    #[error("binding '{0}' is missing from the projection")]
    MissingBinding(String),
    #[error("projection observation stayed contended")]
    Contended,
}

impl KeyCustodyProjection for KvProjection {
    type Error = KvProjectionError;

    async fn apply(&self, event: &KeyBackendEvent) -> Result<(), Self::Error> {
        let mut registrations = BTreeMap::new();
        let mut bindings = BTreeMap::new();
        match event.0.event.as_ref() {
            Some(pb::key_backend_event::Event::Registered(_)) => {}
            Some(pb::key_backend_event::Event::Validated(inner)) => {
                load_registration_into(self, &mut registrations, &inner.key_backend_id).await?;
            }
            Some(pb::key_backend_event::Event::Paused(inner)) => {
                load_registration_into(self, &mut registrations, &inner.key_backend_id).await?;
            }
            Some(pb::key_backend_event::Event::Resumed(inner)) => {
                load_registration_into(self, &mut registrations, &inner.key_backend_id).await?;
            }
            Some(pb::key_backend_event::Event::Retired(inner)) => {
                load_registration_into(self, &mut registrations, &inner.key_backend_id).await?;
            }
            Some(pb::key_backend_event::Event::ValidationFailed(_)) => {}
            Some(pb::key_backend_event::Event::ExternalKeyBound(inner)) => {
                let key_backend_id = inner
                    .key_backend_id
                    .as_option()
                    .map(|id| id.value.clone())
                    .unwrap_or_default();
                if let Some(registration) = self.load_registration(&key_backend_id).await? {
                    registrations.insert(key_backend_id, registration);
                }
                if let Some(key_ref) = inner.key_ref.as_option()
                    && let Some(binding) = self.load_binding(&key_ref.value).await?
                {
                    bindings.insert(key_ref.value.clone(), binding);
                }
            }
            None => return Err(ProjectionApplyError::EventUnset.into()),
        }
        apply_event(&mut registrations, &mut bindings, event)?;
        for registration in registrations.values() {
            self.put_json(&Self::registration_key(&registration.key_backend_id), registration)
                .await?;
        }
        for binding in bindings.values() {
            // A replay may refresh the index but must never overwrite an
            // observed key state, which lives in its own KV namespace.
            let key = Self::binding_key(&binding.key_ref);
            let value = bytes::Bytes::from(serde_json::to_vec(binding)?);
            if let Err(error) = self.store.create(&key, value).await {
                if error.kind() != async_nats::jetstream::kv::CreateErrorKind::AlreadyExists {
                    return Err(error.into());
                }
                let current = self
                    .load_binding(&binding.key_ref)
                    .await?
                    .ok_or(ProjectionApplyError::BindingConflict)?;
                require_same_binding(&current, binding)?;
            }
        }
        Ok(())
    }

    async fn registration(&self, key_backend_id: &str) -> Result<Option<ProjectedRegistration>, Self::Error> {
        self.load_registration(key_backend_id).await
    }

    async fn binding(&self, key_ref: &str) -> Result<Option<ProjectedBinding>, Self::Error> {
        let Some(binding) = self.load_binding(key_ref).await? else {
            return Ok(None);
        };
        Ok(Some(merge_observation(
            binding,
            self.load_observation(key_ref).await?.as_ref(),
        )))
    }

    async fn observe_key_state(
        &self,
        key_ref: &str,
        observation: ProjectedKeyStateObservation,
    ) -> Result<(), Self::Error> {
        if self.load_binding(key_ref).await?.is_none() {
            return Err(KvProjectionError::MissingBinding(key_ref.to_string()));
        }
        let key = Self::observation_key(key_ref);
        let payload = bytes::Bytes::from(serde_json::to_vec(&observation)?);
        for _ in 0..8 {
            let current = self.observations.entry(key.clone()).await?;
            match current {
                Some(entry) if entry.operation == async_nats::jetstream::kv::Operation::Put => {
                    let stored: ProjectedKeyStateObservation = serde_json::from_slice(&entry.value)?;
                    if !observation.supersedes(&stored) {
                        return Ok(());
                    }
                    match self.observations.update(&key, payload.clone(), entry.revision).await {
                        Ok(_) => return Ok(()),
                        Err(error) if error.kind() == async_nats::jetstream::kv::UpdateErrorKind::WrongLastRevision => {
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                _ => match self.observations.create(key.clone(), payload.clone()).await {
                    Ok(_) => return Ok(()),
                    Err(error) if error.kind() == async_nats::jetstream::kv::CreateErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                },
            }
        }
        Err(KvProjectionError::Contended)
    }
}

/// Authoritative registration facts read back from the event stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthoritativeRegistration {
    pub key_backend_id: String,
    pub revision: u64,
    pub tenant: Option<String>,
    pub lifecycle: ProjectedLifecycle,
    pub admission: ProjectedAdmission,
    pub bindings: BTreeMap<String, AuthoritativeBinding>,
}

impl AuthoritativeRegistration {
    /// Builds the authoritative view from replayed stream state.
    pub fn from_state(state: &crate::state::KeyCustodyState) -> Option<Self> {
        let registration = state.registration()?;
        let tenant = registration.tenant().map(str::to_owned);
        let bindings = state
            .bindings()
            .values()
            .filter_map(|binding| {
                let tenant = tenant.clone()?;
                Some((
                    binding.key_ref.value.clone(),
                    AuthoritativeBinding {
                        key_ref: binding.key_ref.value.clone(),
                        key_backend_id: binding.key_backend_id.value.clone(),
                        tenant,
                        purpose: binding.purpose.value.clone(),
                        validation_id: binding.validation.validation_id.clone(),
                        capabilities: binding
                            .required_capabilities
                            .iter()
                            .filter_map(|capability| match *capability {
                                pb::KeyCapability::EnvelopeWrapping => Some(ProjectedCapability::EnvelopeWrapping),
                                pb::KeyCapability::Unspecified => None,
                            })
                            .collect(),
                    },
                ))
            })
            .collect();
        Some(Self {
            key_backend_id: registration.key_backend_id.value.clone(),
            revision: registration.revision.value,
            tenant,
            lifecycle: registration.lifecycle.into(),
            admission: registration.admission.into(),
            bindings,
        })
    }
}

/// One binding as replayed from the authoritative stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthoritativeBinding {
    pub key_ref: String,
    pub key_backend_id: String,
    pub tenant: String,
    pub purpose: String,
    pub validation_id: String,
    pub capabilities: Vec<ProjectedCapability>,
}

/// Reads the authoritative registration state that a serving admission view
/// must consult. A projection-only read is not enough: after a pause commits,
/// a stale projection could still admit a provider call.
pub trait AuthoritativeRegistrationReader: Send + Sync + 'static {
    type Error: std::error::Error + Send + Sync + 'static;

    fn registration(
        &self,
        key_backend_id: &str,
    ) -> impl Future<Output = Result<Option<AuthoritativeRegistration>, Self::Error>> + Send;
}

/// Reads authoritative state by replaying the registration stream.
#[derive(Clone, Debug)]
pub struct RepositoryRegistrationReader<S> {
    repository: crate::repository::KeyCustodyRepository<S>,
}

impl<S> RepositoryRegistrationReader<S> {
    pub fn new(repository: crate::repository::KeyCustodyRepository<S>) -> Self {
        Self { repository }
    }
}

impl<S> AuthoritativeRegistrationReader for RepositoryRegistrationReader<S>
where
    S: trogon_decider_runtime::StreamRead<str> + Clone + Send + Sync + 'static,
{
    type Error = crate::repository::LoadError<<S as trogon_decider_runtime::StreamRead<str>>::Error>;

    async fn registration(&self, key_backend_id: &str) -> Result<Option<AuthoritativeRegistration>, Self::Error> {
        let loaded = self.repository.load(key_backend_id).await?;
        Ok(AuthoritativeRegistration::from_state(&loaded.state))
    }
}

/// Adapts a projection and an authoritative registration reader to the
/// provider-neutral admission port.
///
/// The projection supplies the KeyRef index and the observed key state. The
/// authoritative reader supplies current lifecycle and admission, so a
/// committed pause is observed even when the projection lags. The projected
/// KeyRef, backend id, and tenant must all match the authoritative record.
#[derive(Clone, Debug)]
pub struct AdmissionView<P, A> {
    projection: P,
    authoritative: A,
}

impl<P, A> AdmissionView<P, A> {
    pub fn new(projection: P, authoritative: A) -> Self {
        Self {
            projection,
            authoritative,
        }
    }

    pub fn projection(&self) -> &P {
        &self.projection
    }

    pub fn authoritative(&self) -> &A {
        &self.authoritative
    }
}

impl<P, A> AdmissionView<P, A>
where
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
{
    /// Checks the registration gates that precede a `BindExternalKey`
    /// provider validation: current lifecycle, then admission. The caller
    /// still owns authentication, authorization, and the discovered
    /// key-state/capability gate.
    pub async fn authorize_backend(&self, key_backend_id: &str) -> Result<(), KeyOperationError> {
        let registration = self
            .authoritative
            .registration(key_backend_id)
            .await
            .map_err(|_| KeyOperationError::InternalFailure)?
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?;
        if registration.key_backend_id != key_backend_id {
            return Err(KeyOperationError::BindingMismatch);
        }
        if registration.lifecycle != ProjectedLifecycle::Active {
            return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive));
        }
        if registration.admission == ProjectedAdmission::Paused {
            return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused));
        }
        Ok(())
    }
}

impl<P, A> AdmissionView<P, A>
where
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
{
    /// Resolves one exact KeyRef to its committed custody facts and the
    /// registration revision that owns it. The projection supplies the
    /// KeyRef index; the authoritative stream supplies tenant, purpose,
    /// lifecycle and admission. Every projected field that names the
    /// binding must agree with the committed record.
    pub async fn routed_key(&self, key: &KeyRef) -> Result<RoutedKey, KeyOperationError> {
        let projected = self
            .projection
            .binding(key.as_str())
            .await
            .map_err(|_| KeyOperationError::InternalFailure)?
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?;
        // Use the projected record's own KeyRef for the exact-key comparison;
        // never substitute the caller's requested value.
        if projected.key_ref != key.as_str() {
            return Err(KeyOperationError::BindingMismatch);
        }
        let authoritative = self
            .authoritative
            .registration(&projected.key_backend_id)
            .await
            .map_err(|_| KeyOperationError::InternalFailure)?
            .ok_or(KeyOperationError::InternalFailure)?;
        let authoritative_binding = authoritative
            .bindings
            .get(&projected.key_ref)
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?;
        if authoritative.key_backend_id != projected.key_backend_id
            || authoritative_binding.key_backend_id != projected.key_backend_id
            || authoritative_binding.key_ref != projected.key_ref
        {
            return Err(KeyOperationError::BindingMismatch);
        }
        let tenant = authoritative.tenant.clone().ok_or(KeyOperationError::InternalFailure)?;
        if projected.tenant != tenant
            || authoritative_binding.tenant != tenant
            || projected.purpose != authoritative_binding.purpose
        {
            return Err(KeyOperationError::BindingMismatch);
        }
        let key_ref = KeyRef::new(projected.key_ref).map_err(|_| KeyOperationError::InternalFailure)?;
        let tenant = TenantId::new(tenant).map_err(|_| KeyOperationError::InternalFailure)?;
        let purpose =
            KeyPurpose::new(authoritative_binding.purpose.clone()).map_err(|_| KeyOperationError::InternalFailure)?;
        let capabilities: Vec<KeyCapability> = authoritative_binding
            .capabilities
            .iter()
            .copied()
            .map(KeyCapability::from)
            .collect();
        let projected_capabilities: Vec<KeyCapability> = projected
            .capabilities
            .iter()
            .copied()
            .map(KeyCapability::from)
            .collect();
        if projected_capabilities != capabilities {
            return Err(KeyOperationError::BindingMismatch);
        }
        let binding = KeyBinding::new(
            key_ref.clone(),
            tenant.clone(),
            purpose.clone(),
            projected.state.into(),
            authoritative.admission.into(),
            authoritative.lifecycle.into(),
            capabilities,
        );
        Ok(RoutedKey {
            key_ref,
            key_backend_id: projected.key_backend_id,
            tenant,
            purpose,
            validation_id: authoritative_binding.validation_id.clone(),
            registration_revision: authoritative.revision,
            binding,
        })
    }
}

/// One exact KeyRef resolved through the rebuildable index and the
/// authoritative registration history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedKey {
    pub key_ref: KeyRef,
    pub key_backend_id: String,
    pub tenant: TenantId,
    pub purpose: KeyPurpose,
    pub validation_id: String,
    pub registration_revision: u64,
    pub binding: KeyBinding,
}

impl<P, A> KeyAdmissionView for AdmissionView<P, A>
where
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
{
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        Ok(self.routed_key(key).await?.binding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{binding_validation, tenant_configuration};
    use buffa::MessageField;
    use trogon_nats::test_support::JetStreamTestServer;

    fn registered_event() -> KeyBackendEvent {
        KeyBackendEvent::from_event(pb::key_backend_event::Event::Registered(Box::new(
            pb::KeyBackendRegistered {
                key_backend_id: MessageField::some(pb::KeyBackendId {
                    value: "backend-1".to_string(),
                }),
                configuration: MessageField::some(tenant_configuration("tenant-a")),
            },
        )))
    }

    fn bound_event() -> KeyBackendEvent {
        KeyBackendEvent::from_event(pb::key_backend_event::Event::ExternalKeyBound(Box::new(
            pb::ExternalKeyBound {
                key_backend_id: MessageField::some(pb::KeyBackendId {
                    value: "backend-1".to_string(),
                }),
                key_ref: MessageField::some(pb::KeyRef {
                    value: "key-ref-1".to_string(),
                }),
                purpose: MessageField::some(pb::KeyPurpose {
                    value: "purpose-1".to_string(),
                }),
                required_capabilities: vec![pb::KeyCapability::EnvelopeWrapping.into()],
                validation: MessageField::some(binding_validation()),
            },
        )))
    }

    fn observation(state: ProjectedKeyState, seconds: i64) -> ProjectedKeyStateObservation {
        ProjectedKeyStateObservation::new(state, ObservedAt::new(seconds, 0).expect("valid timestamp"))
    }

    async fn bound_projection() -> InMemoryProjection {
        let projection = InMemoryProjection::new();
        projection.apply(&registered_event()).await.expect("register");
        projection.apply(&bound_event()).await.expect("bind");
        projection
    }

    async fn projected_state(projection: &InMemoryProjection) -> ProjectedKeyState {
        projection
            .binding("key-ref-1")
            .await
            .expect("projection read")
            .expect("binding")
            .state
    }

    #[tokio::test]
    async fn a_newer_veto_survives_projection_replay() {
        let projection = bound_projection().await;
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 1))
            .await
            .expect("active observation");
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
            .await
            .expect("veto observation");

        projection.apply(&bound_event()).await.expect("replay binding");

        assert_eq!(projected_state(&projection).await, ProjectedKeyState::Disabled);
    }

    #[tokio::test]
    async fn a_stale_observation_cannot_re_enable_release() {
        let projection = bound_projection().await;
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
            .await
            .expect("veto observation");
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 1))
            .await
            .expect("stale observation");

        assert_eq!(projected_state(&projection).await, ProjectedKeyState::Disabled);
    }

    #[tokio::test]
    async fn an_equal_timestamp_cannot_re_enable_release() {
        let projection = bound_projection().await;
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
            .await
            .expect("veto observation");
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 2))
            .await
            .expect("tied observation");
        assert_eq!(projected_state(&projection).await, ProjectedKeyState::Disabled);

        let projection = bound_projection().await;
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 2))
            .await
            .expect("active observation");
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
            .await
            .expect("tied veto");
        assert_eq!(projected_state(&projection).await, ProjectedKeyState::Disabled);
    }

    #[tokio::test]
    async fn a_newer_observation_restores_release() {
        let projection = bound_projection().await;
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
            .await
            .expect("veto observation");
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 3))
            .await
            .expect("newer observation");

        assert_eq!(projected_state(&projection).await, ProjectedKeyState::Active);
    }

    #[tokio::test]
    async fn observing_an_unbound_key_ref_is_refused() {
        let projection = InMemoryProjection::new();
        let error = projection
            .observe_key_state("missing", observation(ProjectedKeyState::Disabled, 1))
            .await
            .expect_err("missing binding");
        assert!(matches!(error, InMemoryProjectionError::MissingBinding(_)));
    }

    #[tokio::test]
    async fn a_veto_survives_a_full_index_rebuild() {
        let server = JetStreamTestServer::start().await;
        let js = server.jetstream().await;
        let index = js
            .create_key_value(async_nats::jetstream::kv::Config {
                bucket: "OBSERVATION_INDEX".to_string(),
                ..Default::default()
            })
            .await
            .expect("index bucket");
        let observations = js
            .create_key_value(async_nats::jetstream::kv::Config {
                bucket: "OBSERVATION_STATE".to_string(),
                ..Default::default()
            })
            .await
            .expect("observation bucket");
        let projection = KvProjection::with_observation_store(index, observations.clone());
        projection.apply(&registered_event()).await.expect("register");
        projection.apply(&bound_event()).await.expect("bind");
        projection
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
            .await
            .expect("veto observation");

        // Rebuild the index in a fresh bucket. Only the observation store
        // carries the veto across the rebuild.
        let rebuilt_index = js
            .create_key_value(async_nats::jetstream::kv::Config {
                bucket: "OBSERVATION_INDEX_REBUILT".to_string(),
                ..Default::default()
            })
            .await
            .expect("rebuilt index bucket");
        let rebuilt = KvProjection::with_observation_store(rebuilt_index, observations);
        rebuilt.apply(&registered_event()).await.expect("register");
        rebuilt.apply(&bound_event()).await.expect("bind");
        assert_eq!(
            rebuilt
                .binding("key-ref-1")
                .await
                .expect("projection read")
                .expect("binding")
                .state,
            ProjectedKeyState::Disabled
        );

        rebuilt
            .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 1))
            .await
            .expect("stale observation");
        assert_eq!(
            rebuilt
                .binding("key-ref-1")
                .await
                .expect("projection read")
                .expect("binding")
                .state,
            ProjectedKeyState::Disabled
        );
    }

    #[test]
    fn wire_observations_reject_unspecified_state_and_invalid_time() {
        use buffa_types::google::protobuf::Timestamp;

        let valid = pb::KeyStateObservation {
            state: pb::KeyState::Disabled.into(),
            observed_at: MessageField::some(Timestamp {
                seconds: 1,
                nanos: 0,
                ..Default::default()
            }),
        };
        assert_eq!(
            ProjectedKeyStateObservation::from_proto(&valid),
            Some(observation(ProjectedKeyState::Disabled, 1))
        );

        let unspecified = pb::KeyStateObservation {
            state: pb::KeyState::Unspecified.into(),
            ..valid.clone()
        };
        assert_eq!(ProjectedKeyStateObservation::from_proto(&unspecified), None);

        let zero_time = pb::KeyStateObservation {
            observed_at: MessageField::some(Timestamp {
                seconds: 0,
                nanos: 0,
                ..Default::default()
            }),
            ..valid.clone()
        };
        assert_eq!(ProjectedKeyStateObservation::from_proto(&zero_time), None);

        let invalid_nanos = pb::KeyStateObservation {
            observed_at: MessageField::some(Timestamp {
                seconds: 1,
                nanos: 1_000_000_000,
                ..Default::default()
            }),
            ..valid
        };
        assert_eq!(ProjectedKeyStateObservation::from_proto(&invalid_nanos), None);
    }
}
