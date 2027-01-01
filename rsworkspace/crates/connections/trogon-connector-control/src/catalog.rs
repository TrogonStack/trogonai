//! ConnectorRelease aggregate: immutable reviewed provider definitions.
//!
//! One stream per connector and release ID. Publishing is `NoStream`; standing
//! changes use the observed revision.

use buffa::{Message as _, MessageName as _};
use sha2::{Digest as _, Sha256};
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{EventData, EventDecode, EventEncode, EventIdentity, EventPayloadError, EventType};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::catalog::state::v1alpha1::{self as state_v1, ConnectorRelease};
use trogonai_connections_proto::catalog::v1alpha1 as v1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectorReleaseEvolveError {
    #[error("release stream already has a genesis event")]
    AlreadyPublished,
    #[error("release stream has no genesis event")]
    MissingGenesis,
    #[error("release is already deprecated")]
    AlreadyDeprecated,
    #[error("release is blocked")]
    Blocked,
    #[error("release event is missing its payload")]
    MissingEvent,
    #[error("standing event belongs to a different release")]
    IdentityMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectorReleaseDecideError {
    #[error("release already exists")]
    AlreadyExists,
    #[error("release does not exist")]
    NotFound,
    #[error("release is not published")]
    NotPublished,
    #[error("release id is required")]
    MissingReleaseId,
    #[error("connector id is required")]
    MissingConnectorId,
    #[error("standing command belongs to a different release")]
    IdentityMismatch,
    #[error("definition bytes are required")]
    MissingDefinitionBytes,
    #[error("definition digest must be sha256 over the exact definition bytes")]
    DigestMismatch,
    #[error("definition bytes do not decode to the supplied definition")]
    DefinitionMismatch,
    #[error("definition is invalid: {0}")]
    InvalidDefinition(String),
    #[error("successor must be another release of the same connector")]
    InvalidSuccessor,
}

/// Folded state of one ConnectorRelease stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReleaseState(state_v1::State);

impl ReleaseState {
    pub fn present(&self) -> Option<&ConnectorRelease> {
        match &self.0.state {
            Some(state_v1::state::State::Present(release)) => Some(release),
            _ => None,
        }
    }
}

/// One event on a ConnectorRelease stream.
#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseEvent(pub v1::ConnectorReleaseEvent);

impl ReleaseEvent {
    pub fn into_inner(self) -> v1::ConnectorReleaseEvent {
        self.0
    }
}

/// Publish command for a new ConnectorRelease stream.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishRelease(v1::PublishConnectorRelease);

/// Deprecation command for a published ConnectorRelease.
#[derive(Clone, Debug, PartialEq)]
pub struct DeprecateRelease(v1::DeprecateConnectorRelease);

/// Block command for a published or deprecated ConnectorRelease.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockRelease(v1::BlockConnectorRelease);

fn release_id(value: &types::ConnectorReleaseId) -> Result<&str, ConnectorReleaseDecideError> {
    let value = value.value.as_str();
    if value.is_empty() {
        return Err(ConnectorReleaseDecideError::MissingReleaseId);
    }
    Ok(value)
}

fn connector_id(parent: &types::ConnectorReleaseParent) -> Result<&str, ConnectorReleaseDecideError> {
    let value = parent
        .connector_id
        .as_option()
        .map(|id| id.value.as_str())
        .unwrap_or_default();
    if value.is_empty() {
        return Err(ConnectorReleaseDecideError::MissingConnectorId);
    }
    Ok(value)
}

fn verify_digest(digest: &types::Digest, bytes: &[u8]) -> Result<(), ConnectorReleaseDecideError> {
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(ConnectorReleaseDecideError::DigestMismatch);
    }
    let actual = Sha256::digest(bytes);
    if actual.as_slice() != digest.value.as_slice() {
        return Err(ConnectorReleaseDecideError::DigestMismatch);
    }
    Ok(())
}

fn validate_definition(definition: &v1::ConnectorDefinition) -> Result<(), ConnectorReleaseDecideError> {
    if definition.authentication_methods.is_empty() {
        return Err(ConnectorReleaseDecideError::InvalidDefinition(
            "at least one authentication method is required".to_owned(),
        ));
    }
    if definition
        .authentication_methods
        .iter()
        .any(|method| method.to_i32() == 0)
    {
        return Err(ConnectorReleaseDecideError::InvalidDefinition(
            "authentication method must be specified".to_owned(),
        ));
    }
    if definition.credential_roles.is_empty() {
        return Err(ConnectorReleaseDecideError::InvalidDefinition(
            "at least one credential role is required".to_owned(),
        ));
    }
    let mut roles = std::collections::BTreeSet::new();
    for role in &definition.credential_roles {
        let name = role
            .role
            .as_option()
            .map(|role| role.value.as_str())
            .unwrap_or_default();
        if name.is_empty() || !roles.insert(name.to_owned()) {
            return Err(ConnectorReleaseDecideError::InvalidDefinition(
                "credential roles must be nonempty and unique".to_owned(),
            ));
        }
    }
    let mut hosts = std::collections::BTreeSet::new();
    for host in &definition.egress_hosts {
        if host.host.is_empty() || host.port == 0 || !hosts.insert((host.host.clone(), host.port)) {
            return Err(ConnectorReleaseDecideError::InvalidDefinition(
                "egress hosts must be exact, nonempty, and unique".to_owned(),
            ));
        }
    }
    validate_file_import_rules(definition)?;
    Ok(())
}

fn validate_file_import_rules(definition: &v1::ConnectorDefinition) -> Result<(), ConnectorReleaseDecideError> {
    let Some(proxy) = definition.proxy.as_option() else {
        return Ok(());
    };
    for destination in &proxy.api_destinations {
        let Some(restrictions) = destination.file_import_rules.as_option() else {
            continue;
        };
        if restrictions.rules.is_empty() {
            return Err(ConnectorReleaseDecideError::InvalidDefinition(
                "FILE_IMPORT rules must carry at least one request rule".to_owned(),
            ));
        }
        for request in &restrictions.rules {
            if request.host.as_option() != destination.upstream.as_option()
                || request.methods.len() != 1
                || request.methods[0].as_known() != Some(types::HttpMethod::Get)
                || !request.path_prefix.starts_with('/')
                || request.path_prefix.contains('?')
                || request.path_prefix.contains('#')
            {
                return Err(ConnectorReleaseDecideError::InvalidDefinition(
                    "FILE_IMPORT rules must be GET-only on the binding host".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_publish(command: &v1::PublishConnectorRelease) -> Result<(), ConnectorReleaseDecideError> {
    release_id(
        command
            .release_id
            .as_option()
            .ok_or(ConnectorReleaseDecideError::MissingReleaseId)?,
    )?;
    connector_id(
        command
            .resource_parent
            .as_option()
            .ok_or(ConnectorReleaseDecideError::MissingConnectorId)?,
    )?;
    if command.definition_bytes.is_empty() {
        return Err(ConnectorReleaseDecideError::MissingDefinitionBytes);
    }
    let digest = command
        .definition_digest
        .as_option()
        .ok_or(ConnectorReleaseDecideError::DigestMismatch)?;
    verify_digest(digest, &command.definition_bytes)?;
    let decoded = v1::ConnectorDefinition::decode_from_slice(&command.definition_bytes)
        .map_err(|_| ConnectorReleaseDecideError::DefinitionMismatch)?;
    let supplied = command
        .definition
        .as_option()
        .ok_or(ConnectorReleaseDecideError::DefinitionMismatch)?;
    if &decoded != supplied {
        return Err(ConnectorReleaseDecideError::DefinitionMismatch);
    }
    validate_definition(supplied)
}

/// The final disposition of a connector release.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectorReleaseTerminalReason {
    Blocked,
}

impl Terminal for ReleaseState {
    type Reason = ConnectorReleaseTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        (state.present()?.standing.as_known()? == v1::ConnectorReleaseStanding::Blocked)
            .then_some(ConnectorReleaseTerminalReason::Blocked)
    }
}

impl Evolve<ReleaseEvent> for ReleaseState {
    type Error = ConnectorReleaseEvolveError;

    fn evolve(self, event: &ReleaseEvent) -> Result<Self, Self::Error> {
        let event = event
            .0
            .event
            .as_ref()
            .ok_or(ConnectorReleaseEvolveError::MissingEvent)?;
        let mut state = self;
        let existing = match state.0.state.as_mut() {
            Some(state_v1::state::State::Present(release)) => Some(release.as_mut()),
            _ => None,
        };
        match event {
            v1::connector_release_event::Event::Published(published) => {
                if existing.is_some() {
                    return Err(ConnectorReleaseEvolveError::AlreadyPublished);
                }
                let release = ConnectorRelease {
                    release_id: published.release_id.clone(),
                    definition: published.definition.clone(),
                    definition_digest: published.definition_digest.clone(),
                    definition_bytes: published.definition_bytes.clone(),
                    standing: v1::ConnectorReleaseStanding::Published.into(),
                    deprecation: Default::default(),
                    block_reason: None,
                    resource_parent: published.resource_parent.clone(),
                };
                state.0.state = Some(state_v1::state::State::Present(Box::new(release)));
            }
            v1::connector_release_event::Event::Deprecated(deprecated) => {
                let release = existing.ok_or(ConnectorReleaseEvolveError::MissingGenesis)?;
                if release.release_id != deprecated.release_id || release.resource_parent != deprecated.resource_parent
                {
                    return Err(ConnectorReleaseEvolveError::IdentityMismatch);
                }
                match release.standing.to_i32() {
                    x if x == v1::ConnectorReleaseStanding::Published as i32 => {}
                    x if x == v1::ConnectorReleaseStanding::Deprecated as i32 => {
                        return Err(ConnectorReleaseEvolveError::AlreadyDeprecated);
                    }
                    _ => return Err(ConnectorReleaseEvolveError::Blocked),
                }
                release.standing = v1::ConnectorReleaseStanding::Deprecated.into();
                release.deprecation = deprecated.notice.clone();
            }
            v1::connector_release_event::Event::Blocked(blocked) => {
                let release = existing.ok_or(ConnectorReleaseEvolveError::MissingGenesis)?;
                if release.release_id != blocked.release_id || release.resource_parent != blocked.resource_parent {
                    return Err(ConnectorReleaseEvolveError::IdentityMismatch);
                }
                if release.standing.to_i32() == v1::ConnectorReleaseStanding::Blocked as i32 {
                    return Err(ConnectorReleaseEvolveError::Blocked);
                }
                release.standing = v1::ConnectorReleaseStanding::Blocked.into();
                release.block_reason = Some(blocked.reason);
            }
        }
        Ok(state)
    }
}

impl AsRef<v1::PublishConnectorRelease> for PublishRelease {
    fn as_ref(&self) -> &v1::PublishConnectorRelease {
        &self.0
    }
}

impl TryFrom<v1::PublishConnectorRelease> for PublishRelease {
    type Error = ConnectorReleaseDecideError;

    fn try_from(command: v1::PublishConnectorRelease) -> Result<Self, Self::Error> {
        validate_publish(&command)?;
        Ok(Self(command))
    }
}

impl Decider for PublishRelease {
    type StreamId = str;
    type State = ReleaseState;
    type Event = ReleaseEvent;
    type DecideError = ConnectorReleaseDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.release_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(ConnectorReleaseDecideError::AlreadyExists);
        }
        Ok(Decision::event(ReleaseEvent(v1::ConnectorReleaseEvent {
            event: Some(v1::connector_release_event::Event::Published(Box::new(
                v1::ConnectorReleasePublished {
                    release_id: command.0.release_id.clone(),
                    definition: command.0.definition.clone(),
                    definition_digest: command.0.definition_digest.clone(),
                    definition_bytes: command.0.definition_bytes.clone(),
                    resource_parent: command.0.resource_parent.clone(),
                },
            ))),
        })))
    }
}

impl AsRef<v1::DeprecateConnectorRelease> for DeprecateRelease {
    fn as_ref(&self) -> &v1::DeprecateConnectorRelease {
        &self.0
    }
}

impl TryFrom<v1::DeprecateConnectorRelease> for DeprecateRelease {
    type Error = ConnectorReleaseDecideError;

    fn try_from(command: v1::DeprecateConnectorRelease) -> Result<Self, Self::Error> {
        release_id(
            command
                .release_id
                .as_option()
                .ok_or(ConnectorReleaseDecideError::MissingReleaseId)?,
        )?;
        connector_id(
            command
                .resource_parent
                .as_option()
                .ok_or(ConnectorReleaseDecideError::MissingConnectorId)?,
        )?;
        if let Some(successor) = command
            .notice
            .as_option()
            .and_then(|notice| notice.successor.as_option())
        {
            let same_parent = successor.resource_parent == command.resource_parent;
            let different_release = successor.release_id != command.release_id;
            if !same_parent || !different_release {
                return Err(ConnectorReleaseDecideError::InvalidSuccessor);
            }
        }
        Ok(Self(command))
    }
}

impl Decider for DeprecateRelease {
    type StreamId = str;
    type State = ReleaseState;
    type Event = ReleaseEvent;
    type DecideError = ConnectorReleaseDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.release_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let release = state.present().ok_or(ConnectorReleaseDecideError::NotFound)?;
        if release.release_id != command.0.release_id || release.resource_parent != command.0.resource_parent {
            return Err(ConnectorReleaseDecideError::IdentityMismatch);
        }
        if release.standing.as_known() != Some(v1::ConnectorReleaseStanding::Published) {
            return Err(ConnectorReleaseDecideError::NotPublished);
        }
        Ok(Decision::event(ReleaseEvent(v1::ConnectorReleaseEvent {
            event: Some(v1::connector_release_event::Event::Deprecated(Box::new(
                v1::ConnectorReleaseDeprecated {
                    release_id: command.0.release_id.clone(),
                    notice: command.0.notice.clone(),
                    resource_parent: command.0.resource_parent.clone(),
                },
            ))),
        })))
    }
}

impl AsRef<v1::BlockConnectorRelease> for BlockRelease {
    fn as_ref(&self) -> &v1::BlockConnectorRelease {
        &self.0
    }
}

impl TryFrom<v1::BlockConnectorRelease> for BlockRelease {
    type Error = ConnectorReleaseDecideError;

    fn try_from(command: v1::BlockConnectorRelease) -> Result<Self, Self::Error> {
        release_id(
            command
                .release_id
                .as_option()
                .ok_or(ConnectorReleaseDecideError::MissingReleaseId)?,
        )?;
        connector_id(
            command
                .resource_parent
                .as_option()
                .ok_or(ConnectorReleaseDecideError::MissingConnectorId)?,
        )?;
        if command.reason.to_i32() == v1::ConnectorReleaseBlockReason::Unspecified as i32 {
            return Err(ConnectorReleaseDecideError::InvalidDefinition(
                "block reason is required".to_owned(),
            ));
        }
        Ok(Self(command))
    }
}

impl Decider for BlockRelease {
    type StreamId = str;
    type State = ReleaseState;
    type Event = ReleaseEvent;
    type DecideError = ConnectorReleaseDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.release_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let release = state.present().ok_or(ConnectorReleaseDecideError::NotFound)?;
        if release.release_id != command.0.release_id || release.resource_parent != command.0.resource_parent {
            return Err(ConnectorReleaseDecideError::IdentityMismatch);
        }
        Ok(Decision::event(ReleaseEvent(v1::ConnectorReleaseEvent {
            event: Some(v1::connector_release_event::Event::Blocked(Box::new(
                v1::ConnectorReleaseBlocked {
                    release_id: command.0.release_id.clone(),
                    reason: command.0.reason,
                    resource_parent: command.0.resource_parent.clone(),
                },
            ))),
        })))
    }
}

impl EventType for ReleaseEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::connector_release_event::Event::Published(_)) => Ok(v1::ConnectorReleasePublished::FULL_NAME),
            Some(v1::connector_release_event::Event::Deprecated(_)) => Ok(v1::ConnectorReleaseDeprecated::FULL_NAME),
            Some(v1::connector_release_event::Event::Blocked(_)) => Ok(v1::ConnectorReleaseBlocked::FULL_NAME),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventEncode for ReleaseEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::connector_release_event::Event::Published(event)) => Ok(event.encode_to_vec()),
            Some(v1::connector_release_event::Event::Deprecated(event)) => Ok(event.encode_to_vec()),
            Some(v1::connector_release_event::Event::Blocked(event)) => Ok(event.encode_to_vec()),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for ReleaseEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let decoded = if event.event_type == v1::ConnectorReleasePublished::FULL_NAME {
            v1::ConnectorReleasePublished::decode_from_slice(event.payload)
                .map(|event| v1::connector_release_event::Event::Published(Box::new(event)))
        } else if event.event_type == v1::ConnectorReleaseDeprecated::FULL_NAME {
            v1::ConnectorReleaseDeprecated::decode_from_slice(event.payload)
                .map(|event| v1::connector_release_event::Event::Deprecated(Box::new(event)))
        } else if event.event_type == v1::ConnectorReleaseBlocked::FULL_NAME {
            v1::ConnectorReleaseBlocked::decode_from_slice(event.payload)
                .map(|event| v1::connector_release_event::Event::Blocked(Box::new(event)))
        } else {
            return Ok(None);
        };
        match decoded {
            Ok(event) => Ok(Some(ReleaseEvent(v1::ConnectorReleaseEvent { event: Some(event) }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

impl EventIdentity for ReleaseEvent {}

#[cfg(test)]
mod tests;
