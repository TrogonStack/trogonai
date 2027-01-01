use buffa::MessageField;
use chrono::{DateTime, Utc};
use trogon_decider::{Active, Decider, Decision, Events, WritePrecondition};
use trogonai_base_proto::convert::timestamp_from_datetime;
use trogonai_peers_proto::v1alpha1::{self as proto, PeerEvent};

use super::domain::{CollaborationRef, ConnectorId, EnrollmentIdentity, PeerDisplayName, PeerId};
use super::state::PeerState;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnrollError {
    #[error("peer communication identity is already enrolled")]
    AlreadyEnrolled,
}

#[derive(Debug, Clone)]
pub struct Enroll {
    identity: EnrollmentIdentity,
    connector_id: ConnectorId,
    collaboration: CollaborationRef,
    display_name: PeerDisplayName,
    now: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

impl Enroll {
    pub fn new(
        identity: EnrollmentIdentity,
        connector_id: ConnectorId,
        collaboration: CollaborationRef,
        display_name: PeerDisplayName,
        now: DateTime<Utc>,
    ) -> Result<Self, super::PeerTimeError> {
        Ok(Self {
            identity,
            connector_id,
            collaboration,
            display_name,
            now,
            expires_at: super::command_time::lease_deadline(now)?,
        })
    }

    pub fn identity(&self) -> &EnrollmentIdentity {
        &self.identity
    }

    pub fn connector_id(&self) -> &ConnectorId {
        &self.connector_id
    }

    pub fn collaboration(&self) -> &CollaborationRef {
        &self.collaboration
    }

    pub fn display_name(&self) -> &PeerDisplayName {
        &self.display_name
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.now
    }
}

impl Decider for Enroll {
    type StreamId = PeerId;
    type State = PeerState;
    type Event = PeerEvent;
    type DecideError = EnrollError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        self.identity.peer_id()
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.enrollment.is_set() {
            return Err(EnrollError::AlreadyEnrolled);
        }
        let identity = &command.identity;
        let enrollment = proto::PeerEnrollment {
            peer_id: Some(identity.peer_id().as_str().to_owned()),
            tenant_id: Some(identity.owner().tenant().as_str().to_owned()),
            caller_id: Some(identity.owner().caller().as_str().to_owned()),
            installation_id: Some(identity.installation().as_str().to_owned()),
            native_session_id: Some(identity.native_session().as_str().to_owned()),
            collaboration_ref: Some(command.collaboration.as_str().to_owned()),
            display_name: Some(command.display_name.as_str().to_owned()),
            enrolled_at: MessageField::some(timestamp_from_datetime(&command.now)),
            identity_version: Some(PeerId::IDENTITY_VERSION.into()),
        };
        let attachment = proto::PeerAttachment {
            attachment_ref: MessageField::some(proto::AttachmentRef {
                peer_id: Some(identity.peer_id().as_str().to_owned()),
                connector_id: Some(command.connector_id.as_str().to_owned()),
                generation: Some(1),
            }),
            status: Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED.into()),
            observed_at: MessageField::some(timestamp_from_datetime(&command.now)),
            expires_at: MessageField::some(timestamp_from_datetime(&command.expires_at)),
        };
        Ok(Decision::events(Events::from_first(
            PeerEvent {
                event: Some(
                    proto::PeerEnrolled {
                        enrollment: MessageField::some(enrollment),
                    }
                    .into(),
                ),
            },
            vec![PeerEvent {
                event: Some(
                    proto::PeerAttached {
                        attachment: MessageField::some(attachment),
                    }
                    .into(),
                ),
            }],
        )))
    }
}
