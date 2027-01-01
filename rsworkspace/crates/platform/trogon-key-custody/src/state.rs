//! Event-sourced state for one key backend registration and its bindings.

use std::collections::BTreeMap;

use buffa::MessageField;
use trogon_decider::{Evolve, Terminal, TerminalCheck};

use crate::event_codec::KeyBackendEvent;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

/// The durable state of one registration stream, including every KeyRef bound
/// to it (ADR#0030 Decision 4).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyCustodyState {
    registration: Option<RegistrationState>,
    bindings: BTreeMap<String, BoundKey>,
}

impl KeyCustodyState {
    pub fn registration(&self) -> Option<&RegistrationState> {
        self.registration.as_ref()
    }

    pub fn bindings(&self) -> &BTreeMap<String, BoundKey> {
        &self.bindings
    }

    pub fn binding(&self, key_ref: &str) -> Option<&BoundKey> {
        self.bindings.get(key_ref)
    }

    pub fn is_registered(&self) -> bool {
        self.registration.is_some()
    }
}

/// The current registration facts folded from the stream.
#[derive(Clone, Debug, PartialEq)]
pub struct RegistrationState {
    pub key_backend_id: pb::KeyBackendId,
    pub revision: pb::RegistrationRevision,
    pub configuration: pb::KeyBackendConfiguration,
    pub lifecycle: pb::KeyBackendLifecycle,
    pub admission: pb::KeyBackendAdmission,
    pub health: Option<pb::KeyBackendHealth>,
}

impl RegistrationState {
    /// The tenant that owns this registration, when it is tenant-owned.
    pub fn tenant(&self) -> Option<&str> {
        let owner = self.configuration.owner.as_option()?.owner.as_ref()?;
        match owner {
            pb::key_backend_owner::Owner::Tenant(node) => Some(node.value.as_str()),
            pb::key_backend_owner::Owner::Platform(_) => None,
        }
    }
}

/// One KeyRef bound to the registration. The provider locator is deliberately
/// absent: the event contract keeps it in service-private binding state
/// (ADR#0030 Decision 4).
#[derive(Clone, Debug, PartialEq)]
pub struct BoundKey {
    pub key_ref: pb::KeyRef,
    pub key_backend_id: pb::KeyBackendId,
    pub purpose: pb::KeyPurpose,
    pub required_capabilities: Vec<pb::KeyCapability>,
    pub validation: pb::KeyBindingValidationRef,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("event is missing its concrete case")]
    MissingEvent,
    #[error("event is missing required field {0}")]
    MissingField(&'static str),
    #[error("registration already exists")]
    RegistrationAlreadyExists,
    #[error("registration is missing")]
    RegistrationMissing,
    #[error("event {event} is invalid while lifecycle is {lifecycle:?}")]
    InvalidLifecycle {
        event: &'static str,
        lifecycle: pb::KeyBackendLifecycle,
    },
    #[error("event {event} is invalid while admission is {admission:?}")]
    InvalidAdmission {
        event: &'static str,
        admission: pb::KeyBackendAdmission,
    },
    #[error("validated event must record a connected observation")]
    NotConnected,
    #[error("validation_failed event must record a failed observation")]
    NotFailed,
    #[error("event names a different registration")]
    RegistrationMismatch,
    #[error("key ref '{0}' is already bound")]
    KeyRefAlreadyBound(String),
    #[error("key capability value {0} is unspecified or unknown")]
    UnknownCapability(i32),
    #[error("binding must require at least one capability")]
    MissingCapabilities,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyBackendTerminalReason {
    Retired,
}

impl Terminal for KeyCustodyState {
    type Reason = KeyBackendTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        state
            .registration()
            .is_some_and(|registration| registration.lifecycle == pb::KeyBackendLifecycle::Retired)
            .then_some(KeyBackendTerminalReason::Retired)
    }
}

impl Evolve<KeyBackendEvent> for KeyCustodyState {
    type Error = EvolveError;

    fn evolve(self, event: &KeyBackendEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.0.event.as_ref().ok_or(EvolveError::MissingEvent)? {
            pb::key_backend_event::Event::Registered(inner) => state.apply_registered(inner)?,
            pb::key_backend_event::Event::Validated(inner) => state.apply_validated(inner)?,
            pb::key_backend_event::Event::ValidationFailed(inner) => {
                state.apply_validation_failed(inner)?;
            }
            pb::key_backend_event::Event::Paused(inner) => state.apply_paused(inner)?,
            pb::key_backend_event::Event::Resumed(inner) => state.apply_resumed(inner)?,
            pb::key_backend_event::Event::Retired(inner) => state.apply_retired(inner)?,
            pb::key_backend_event::Event::ExternalKeyBound(inner) => {
                state.apply_external_key_bound(inner)?;
            }
        }
        Ok(state)
    }
}

impl KeyCustodyState {
    fn registration_mut(&mut self) -> Result<&mut RegistrationState, EvolveError> {
        self.registration.as_mut().ok_or(EvolveError::RegistrationMissing)
    }

    fn apply_registered(&mut self, event: &pb::KeyBackendRegistered) -> Result<(), EvolveError> {
        if self.registration.is_some() {
            return Err(EvolveError::RegistrationAlreadyExists);
        }
        let key_backend_id = required(&event.key_backend_id, "key_backend_id")?;
        let configuration = required(&event.configuration, "configuration")?;
        self.registration = Some(RegistrationState {
            key_backend_id,
            revision: pb::RegistrationRevision { value: 1 },
            configuration,
            lifecycle: pb::KeyBackendLifecycle::PendingValidation,
            admission: pb::KeyBackendAdmission::Enabled,
            health: None,
        });
        Ok(())
    }

    fn apply_validated(&mut self, event: &pb::KeyBackendValidated) -> Result<(), EvolveError> {
        let registration = self.registration_mut()?;
        require_same_backend(registration, &event.key_backend_id)?;
        require_lifecycle(registration, "validated", pb::KeyBackendLifecycle::PendingValidation)?;
        let validation = required(&event.validation, "validation")?;
        let observation = required(&validation.observation, "validation.observation")?;
        if !matches!(observation.status, Some(pb::key_backend_health::Status::Connected(_))) {
            return Err(EvolveError::NotConnected);
        }
        registration.lifecycle = pb::KeyBackendLifecycle::Active;
        registration.health = Some(observation);
        Ok(())
    }

    fn apply_validation_failed(&mut self, event: &pb::KeyBackendValidationFailed) -> Result<(), EvolveError> {
        let registration = self.registration_mut()?;
        require_same_backend(registration, &event.key_backend_id)?;
        let validation = required(&event.validation, "validation")?;
        let observation = required(&validation.observation, "validation.observation")?;
        if !matches!(observation.status, Some(pb::key_backend_health::Status::Failed(_))) {
            return Err(EvolveError::NotFailed);
        }
        registration.health = Some(observation);
        Ok(())
    }

    fn apply_paused(&mut self, event: &pb::KeyBackendPaused) -> Result<(), EvolveError> {
        let registration = self.registration_mut()?;
        require_same_backend(registration, &event.key_backend_id)?;
        require_lifecycle(registration, "paused", pb::KeyBackendLifecycle::Active)?;
        if registration.admission != pb::KeyBackendAdmission::Enabled {
            return Err(EvolveError::InvalidAdmission {
                event: "paused",
                admission: registration.admission,
            });
        }
        registration.admission = pb::KeyBackendAdmission::Paused;
        Ok(())
    }

    fn apply_resumed(&mut self, event: &pb::KeyBackendResumed) -> Result<(), EvolveError> {
        let registration = self.registration_mut()?;
        require_same_backend(registration, &event.key_backend_id)?;
        require_lifecycle(registration, "resumed", pb::KeyBackendLifecycle::Active)?;
        if registration.admission != pb::KeyBackendAdmission::Paused {
            return Err(EvolveError::InvalidAdmission {
                event: "resumed",
                admission: registration.admission,
            });
        }
        let validation = required(&event.validation, "validation")?;
        let observation = required(&validation.observation, "validation.observation")?;
        if !matches!(observation.status, Some(pb::key_backend_health::Status::Connected(_))) {
            return Err(EvolveError::NotConnected);
        }
        registration.admission = pb::KeyBackendAdmission::Enabled;
        registration.health = Some(observation);
        Ok(())
    }

    fn apply_retired(&mut self, event: &pb::KeyBackendRetired) -> Result<(), EvolveError> {
        let registration = self.registration_mut()?;
        require_same_backend(registration, &event.key_backend_id)?;
        if !matches!(
            registration.lifecycle,
            pb::KeyBackendLifecycle::PendingValidation | pb::KeyBackendLifecycle::Active
        ) {
            return Err(EvolveError::InvalidLifecycle {
                event: "retired",
                lifecycle: registration.lifecycle,
            });
        }
        registration.lifecycle = pb::KeyBackendLifecycle::Retired;
        Ok(())
    }

    fn apply_external_key_bound(&mut self, event: &pb::ExternalKeyBound) -> Result<(), EvolveError> {
        let registration = self.registration_mut()?;
        require_lifecycle(registration, "external_key_bound", pb::KeyBackendLifecycle::Active)?;
        let key_backend_id = required(&event.key_backend_id, "key_backend_id")?;
        if key_backend_id != registration.key_backend_id {
            return Err(EvolveError::RegistrationMismatch);
        }
        let key_ref = required(&event.key_ref, "key_ref")?;
        if self.bindings.contains_key(&key_ref.value) {
            return Err(EvolveError::KeyRefAlreadyBound(key_ref.value));
        }
        let purpose = required(&event.purpose, "purpose")?;
        let validation = required(&event.validation, "validation")?;
        let mut required_capabilities = Vec::with_capacity(event.required_capabilities.len());
        for capability in &event.required_capabilities {
            match capability.as_known() {
                Some(pb::KeyCapability::EnvelopeWrapping) => {
                    required_capabilities.push(pb::KeyCapability::EnvelopeWrapping);
                }
                Some(pb::KeyCapability::JwsSigning) => {
                    required_capabilities.push(pb::KeyCapability::JwsSigning);
                }
                _ => return Err(EvolveError::UnknownCapability(capability.to_i32())),
            }
        }
        if required_capabilities.is_empty() {
            return Err(EvolveError::MissingCapabilities);
        }
        self.bindings.insert(
            key_ref.value.clone(),
            BoundKey {
                key_ref,
                key_backend_id,
                purpose,
                required_capabilities,
                validation,
            },
        );
        Ok(())
    }
}

fn required<T: Clone + Default, P: buffa::ProtoBox<T>>(
    field: &MessageField<T, P>,
    name: &'static str,
) -> Result<T, EvolveError> {
    field.as_option().cloned().ok_or(EvolveError::MissingField(name))
}

fn require_same_backend(
    registration: &RegistrationState,
    field: &MessageField<pb::KeyBackendId, buffa::Inline<pb::KeyBackendId>>,
) -> Result<(), EvolveError> {
    let key_backend_id = field.as_option().ok_or(EvolveError::MissingField("key_backend_id"))?;
    if key_backend_id != &registration.key_backend_id {
        return Err(EvolveError::RegistrationMismatch);
    }
    Ok(())
}

fn require_lifecycle(
    registration: &RegistrationState,
    event: &'static str,
    expected: pb::KeyBackendLifecycle,
) -> Result<(), EvolveError> {
    if registration.lifecycle != expected {
        return Err(EvolveError::InvalidLifecycle {
            event,
            lifecycle: registration.lifecycle,
        });
    }
    Ok(())
}
