//! ConnectorRelease aggregate: immutable reviewed provider definitions.
//!
//! One stream per connector and release ID. Publishing is `NoStream`; standing
//! changes use the observed revision.

use buffa::{Message as _, MessageName as _};
use sha2::{Digest as _, Sha256};
use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};
use trogonai_proto::connections::catalog::state::v1alpha1::{self as state_v1, ConnectorRelease};
use trogonai_proto::connections::catalog::v1alpha1 as v1;
use trogonai_proto::connections::types::v1alpha1 as types;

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
    #[error("release is already blocked")]
    AlreadyBlocked,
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
pub struct ReleaseState(pub state_v1::State);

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
pub struct PublishRelease(pub v1::PublishConnectorRelease);

/// Deprecation command for a published ConnectorRelease.
#[derive(Clone, Debug, PartialEq)]
pub struct DeprecateRelease(pub v1::DeprecateConnectorRelease);

/// Block command for a published or deprecated ConnectorRelease.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockRelease(pub v1::BlockConnectorRelease);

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
    Ok(())
}

fn validate_publish(command: &v1::PublishConnectorRelease) -> Result<(), ConnectorReleaseDecideError> {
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

impl Evolve<ReleaseEvent> for ReleaseState {
    type Error = ConnectorReleaseEvolveError;

    fn evolve(self, event: &ReleaseEvent) -> Result<Self, Self::Error> {
        let event = event
            .0
            .event
            .as_ref()
            .ok_or(ConnectorReleaseEvolveError::MissingEvent)?;
        match event {
            v1::connector_release_event::Event::Published(published) => {
                if self.present().is_some() {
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
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(release))),
                }))
            }
            v1::connector_release_event::Event::Deprecated(deprecated) => {
                let mut release = self
                    .present()
                    .cloned()
                    .ok_or(ConnectorReleaseEvolveError::MissingGenesis)?;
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
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(release))),
                }))
            }
            v1::connector_release_event::Event::Blocked(blocked) => {
                let mut release = self
                    .present()
                    .cloned()
                    .ok_or(ConnectorReleaseEvolveError::MissingGenesis)?;
                if release.release_id != blocked.release_id || release.resource_parent != blocked.resource_parent {
                    return Err(ConnectorReleaseEvolveError::IdentityMismatch);
                }
                if release.standing.to_i32() == v1::ConnectorReleaseStanding::Blocked as i32 {
                    return Err(ConnectorReleaseEvolveError::Blocked);
                }
                release.standing = v1::ConnectorReleaseStanding::Blocked.into();
                release.block_reason = Some(blocked.reason);
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(release))),
                }))
            }
        }
    }
}

impl Decider for PublishRelease {
    type StreamId = str;
    type State = ReleaseState;
    type Event = ReleaseEvent;
    type DecideError = ConnectorReleaseDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        self.0
            .release_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(ConnectorReleaseDecideError::AlreadyExists);
        }
        validate_publish(&command.0)?;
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

impl Decider for DeprecateRelease {
    type StreamId = str;
    type State = ReleaseState;
    type Event = ReleaseEvent;
    type DecideError = ConnectorReleaseDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        self.0
            .release_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let release = state.present().ok_or(ConnectorReleaseDecideError::NotFound)?;
        if release.release_id != command.0.release_id || release.resource_parent != command.0.resource_parent {
            return Err(ConnectorReleaseDecideError::IdentityMismatch);
        }
        match release.standing.to_i32() {
            x if x == v1::ConnectorReleaseStanding::Published as i32 => {}
            x if x == v1::ConnectorReleaseStanding::Deprecated as i32 => {
                return Err(ConnectorReleaseDecideError::NotPublished);
            }
            _ => return Err(ConnectorReleaseDecideError::AlreadyBlocked),
        }
        if let Some(successor) = command
            .0
            .notice
            .as_option()
            .and_then(|notice| notice.successor.as_option())
        {
            let same_parent = successor.resource_parent == command.0.resource_parent;
            let different_release = successor.release_id != command.0.release_id;
            if !same_parent || !different_release {
                return Err(ConnectorReleaseDecideError::InvalidSuccessor);
            }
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

impl Decider for BlockRelease {
    type StreamId = str;
    type State = ReleaseState;
    type Event = ReleaseEvent;
    type DecideError = ConnectorReleaseDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        self.0
            .release_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let release = state.present().ok_or(ConnectorReleaseDecideError::NotFound)?;
        if release.release_id != command.0.release_id || release.resource_parent != command.0.resource_parent {
            return Err(ConnectorReleaseDecideError::IdentityMismatch);
        }
        if release.standing.to_i32() == v1::ConnectorReleaseStanding::Blocked as i32 {
            return Err(ConnectorReleaseDecideError::AlreadyBlocked);
        }
        if command.0.reason.to_i32() == v1::ConnectorReleaseBlockReason::Unspecified as i32 {
            return Err(ConnectorReleaseDecideError::InvalidDefinition(
                "block reason is required".to_owned(),
            ));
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

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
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
            return Ok(EventDecodeOutcome::Skipped);
        };
        match decoded {
            Ok(event) => Ok(EventDecodeOutcome::Decoded(ReleaseEvent(v1::ConnectorReleaseEvent {
                event: Some(event),
            }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

impl EventIdentity for ReleaseEvent {}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    fn digest(bytes: &[u8]) -> types::Digest {
        types::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(bytes).to_vec(),
        }
    }

    fn definition() -> v1::ConnectorDefinition {
        v1::ConnectorDefinition {
            authentication_methods: vec![v1::AuthenticationMethod::OauthAuthorizationCode.into()],
            credential_roles: vec![v1::CredentialRoleDefinition {
                role: types::CredentialRoleName {
                    value: "access".to_owned(),
                }
                .into(),
                kind: v1::CredentialRoleKind::OauthTokenSet.into(),
                authentication_method: v1::AuthenticationMethod::OauthAuthorizationCode.into(),
            }],
            egress_hosts: vec![trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost {
                host: "api.example.invalid".to_owned(),
                port: 443,
            }],
            ..Default::default()
        }
    }

    fn publish() -> PublishRelease {
        let definition = definition();
        let definition_bytes = definition.encode_to_vec();
        PublishRelease(v1::PublishConnectorRelease {
            release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
            definition: definition.into(),
            definition_digest: digest(&definition_bytes).into(),
            definition_bytes,
            resource_parent: types::ConnectorReleaseParent {
                connector_id: types::ConnectorId {
                    value: "linear".to_owned(),
                }
                .into(),
            }
            .into(),
        })
    }

    fn decide_event<C: Decider<State = ReleaseState, Event = ReleaseEvent>>(
        state: &ReleaseState,
        command: &C,
    ) -> ReleaseEvent {
        match C::decide(state, command).expect("decide") {
            Decision::Events(events) => events.into_iter().next().expect("one event"),
            _ => panic!("unexpected act decision"),
        }
    }

    #[test]
    fn publishes_and_folds_a_release() {
        let command = publish();
        let state = ReleaseState::default();
        let event = decide_event(&state, &command);
        let state = state.evolve(&event).expect("evolve");
        let release = state.present().expect("present release");
        assert_eq!(
            release.standing.to_i32(),
            v1::ConnectorReleaseStanding::Published as i32
        );
        assert_eq!(release.definition_bytes, command.0.definition_bytes);
    }

    #[test]
    fn rejects_a_digest_over_different_bytes() {
        let mut command = publish();
        command.0.definition_digest = digest(b"other").into();
        let error = PublishRelease::decide(&ReleaseState::default(), &command).expect_err("digest must fail");
        assert_eq!(error, ConnectorReleaseDecideError::DigestMismatch);
    }

    #[test]
    fn deprecates_then_blocks_a_release() {
        let publish = publish();
        let state = ReleaseState::default();
        let event = decide_event(&state, &publish);
        let state = state.evolve(&event).expect("evolve");
        let deprecate = DeprecateRelease(v1::DeprecateConnectorRelease {
            release_id: publish.0.release_id.clone(),
            notice: v1::DeprecationNotice {
                reason: v1::ConnectorReleaseDeprecationReason::Superseded.into(),
                successor: Default::default(),
                sunset_at: Default::default(),
            }
            .into(),
            resource_parent: publish.0.resource_parent.clone(),
        });
        let event = decide_event(&state, &deprecate);
        let state = state.evolve(&event).expect("evolve");
        let block = BlockRelease(v1::BlockConnectorRelease {
            release_id: publish.0.release_id,
            reason: v1::ConnectorReleaseBlockReason::Defect.into(),
            resource_parent: publish.0.resource_parent,
        });
        let event = decide_event(&state, &block);
        let state = state.evolve(&event).expect("evolve");
        let release = state.present().expect("present release");
        assert_eq!(release.standing.to_i32(), v1::ConnectorReleaseStanding::Blocked as i32);
        assert!(release.deprecation.is_set());
        assert_eq!(
            release.block_reason.map(|reason| reason.to_i32()),
            Some(v1::ConnectorReleaseBlockReason::Defect as i32)
        );
    }

    #[test]
    fn refuses_standing_changes_for_a_different_release_identity() {
        let publish = publish();
        let state = ReleaseState::default()
            .evolve(&decide_event(&ReleaseState::default(), &publish))
            .expect("publish release");
        let mut block = BlockRelease(v1::BlockConnectorRelease {
            release_id: publish.0.release_id.clone(),
            reason: v1::ConnectorReleaseBlockReason::Defect.into(),
            resource_parent: publish.0.resource_parent.clone(),
        });
        let event = decide_event(&state, &block);
        let v1::connector_release_event::Event::Blocked(mut blocked) = event.0.event.expect("event") else {
            panic!("expected block event");
        };
        for (parent, id) in [
            (
                types::ConnectorReleaseParent {
                    connector_id: types::ConnectorId { value: "other".into() }.into(),
                }
                .into(),
                publish.0.release_id.clone(),
            ),
            (
                publish.0.resource_parent.clone(),
                types::ConnectorReleaseId { value: "v2".into() }.into(),
            ),
        ] {
            block.0.resource_parent = parent;
            block.0.release_id = id;
            assert!(BlockRelease::decide(&state, &block).is_err());
            blocked.resource_parent = block.0.resource_parent.clone();
            blocked.release_id = block.0.release_id.clone();
            assert!(
                state
                    .clone()
                    .evolve(&ReleaseEvent(v1::ConnectorReleaseEvent {
                        event: Some(v1::connector_release_event::Event::Blocked(blocked.clone())),
                    }))
                    .is_err()
            );
        }
    }

    #[test]
    fn codec_round_trips_each_event() {
        let publish = publish();
        let event = decide_event(&ReleaseState::default(), &publish);
        let encoded = event.encode().expect("encode");
        let decoded =
            match ReleaseEvent::decode(EventData::new(event.event_type().expect("type"), &encoded)).expect("decode") {
                EventDecodeOutcome::Decoded(decoded) => decoded,
                other => panic!("unexpected decode outcome: {other:?}"),
            };
        assert_eq!(decoded, event);
    }
}
