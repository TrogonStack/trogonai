use buffa::MessageField;
use chrono::{DateTime, Utc};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_base_proto::convert::timestamp_from_datetime;
use trogonai_peers_proto::v1alpha1::{self as proto, PeerEvent};

use super::domain::{CollaborationRef, ConnectorId, EnrollmentIdentity, PeerId};
use super::state::{self, PeerState};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AttachError {
    #[error("peer communication identity is not enrolled")]
    MissingEnrollment,
    #[error("peer enrollment identity does not match")]
    IdentityMismatch,
    #[error("collaboration reference cannot change for an enrolled identity")]
    CollaborationMismatch,
    #[error("the same connector is already attached")]
    AlreadyAttached,
    #[error("another connector holds the active attachment")]
    InUse,
    #[error("service time precedes the last attachment observation")]
    ClockRegression,
    #[error("attachment generation cannot advance")]
    GenerationOverflow,
    #[error("the initial attachment has not been recorded")]
    MissingAttachment,
}

#[derive(Debug, Clone)]
pub struct Attach {
    identity: EnrollmentIdentity,
    connector_id: ConnectorId,
    collaboration: CollaborationRef,
    now: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

impl Attach {
    pub fn new(
        identity: EnrollmentIdentity,
        connector_id: ConnectorId,
        collaboration: CollaborationRef,
        now: DateTime<Utc>,
    ) -> Result<Self, super::PeerTimeError> {
        Ok(Self {
            identity,
            connector_id,
            collaboration,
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
    pub fn now(&self) -> DateTime<Utc> {
        self.now
    }
}

impl Decider for Attach {
    type StreamId = PeerId;
    type State = PeerState;
    type Event = PeerEvent;
    type DecideError = AttachError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &Self::StreamId {
        self.identity.peer_id()
    }
    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let enrollment = state.facts.as_ref().ok_or(AttachError::MissingEnrollment)?;
        if enrollment.identity() != &command.identity {
            return Err(AttachError::IdentityMismatch);
        }
        if enrollment.collaboration() != &command.collaboration {
            return Err(AttachError::CollaborationMismatch);
        }
        let previous = state.attachment.as_option().ok_or(AttachError::MissingAttachment)?;

        if state::compare_time(&previous.observed_at, command.now).is_gt() {
            return Err(AttachError::ClockRegression);
        }
        if previous.status.and_then(|status| status.as_known())
            == Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED)
            && state::compare_time(&previous.expires_at, command.now).is_gt()
        {
            return Err(
                if previous.attachment_ref.connector_id.as_deref() == Some(command.connector_id.as_str()) {
                    AttachError::AlreadyAttached
                } else {
                    AttachError::InUse
                },
            );
        }
        let generation = previous
            .attachment_ref
            .generation
            .and_then(|generation| generation.checked_add(1))
            .ok_or(AttachError::GenerationOverflow)?;
        let attachment = proto::PeerAttachment {
            attachment_ref: MessageField::some(proto::AttachmentRef {
                peer_id: Some(command.identity.peer_id().to_string()),
                connector_id: Some(command.connector_id.as_str().to_owned()),
                generation: Some(generation),
            }),
            status: Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED.into()),
            observed_at: MessageField::some(timestamp_from_datetime(&command.now)),
            expires_at: MessageField::some(timestamp_from_datetime(&command.expires_at)),
        };
        Ok(Decision::event(PeerEvent {
            event: Some(
                proto::PeerAttached {
                    attachment: MessageField::some(attachment),
                }
                .into(),
            ),
        }))
    }
}
