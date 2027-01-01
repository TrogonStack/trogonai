use super::domain::{AttachmentRef, PeerId, PeerObservation, TrustedPeerOwner};
pub use super::heartbeat_error::HeartbeatError;
use super::state::{self, PeerState};
use buffa::MessageField;
use chrono::{DateTime, Utc};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_base_proto::convert::timestamp_from_datetime;
use trogonai_peers_proto::v1alpha1::{self as proto, PeerEvent};

#[derive(Debug, Clone)]
pub struct Heartbeat {
    owner: TrustedPeerOwner,
    attachment: AttachmentRef,
    observation: PeerObservation,
    now: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}
impl Heartbeat {
    pub fn new(
        owner: TrustedPeerOwner,
        attachment: AttachmentRef,
        observation: PeerObservation,
        now: DateTime<Utc>,
    ) -> Result<Self, super::PeerTimeError> {
        if observation.active_at().is_some_and(|active| active > now) {
            return Err(super::PeerTimeError::FutureActivity);
        }
        Ok(Self {
            owner,
            attachment,
            observation,
            now,
            expires_at: super::command_time::lease_deadline(now)?,
        })
    }
    pub fn owner(&self) -> &TrustedPeerOwner {
        &self.owner
    }
    pub fn attachment(&self) -> &AttachmentRef {
        &self.attachment
    }
    pub fn observation(&self) -> &PeerObservation {
        &self.observation
    }
    pub fn now(&self) -> DateTime<Utc> {
        self.now
    }
}
impl Decider for Heartbeat {
    type StreamId = PeerId;
    type State = PeerState;
    type Event = PeerEvent;
    type DecideError = HeartbeatError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &PeerId {
        self.attachment.peer_id()
    }
    fn decide(state: Active<PeerState>, command: &Self) -> Result<Decision<Self>, HeartbeatError> {
        let state = state.into_state();
        let previous = guard_live_attachment(state, &command.owner, &command.attachment, command.now)?;
        let previous_activity = state.active_at.as_option();
        if command.observation.active_at().is_some_and(|active| {
            previous_activity.is_some_and(|previous| state::compare_time(previous, active).is_gt())
        }) {
            return Err(HeartbeatError::InvalidActivity);
        }
        let attachment = proto::PeerAttachment {
            attachment_ref: previous.attachment_ref.clone(),
            status: previous.status,
            observed_at: MessageField::some(timestamp_from_datetime(&command.now)),
            expires_at: MessageField::some(timestamp_from_datetime(&command.expires_at)),
        };
        let active_at = command
            .observation
            .active_at()
            .map(|at| MessageField::some(timestamp_from_datetime(&at)))
            .unwrap_or_else(|| state.active_at.clone());
        Ok(Decision::event(PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(attachment),
                    availability: Some(command.observation.availability().into()),
                    condition: command.observation.condition().map(Into::into),
                    active_at,
                }
                .into(),
            ),
        }))
    }
}

/// Reads the live owner-bound attachment from an authentic peer history without deciding a write.
pub fn guard_live_attachment<'a>(
    state: &'a PeerState,
    owner: &TrustedPeerOwner,
    reference: &AttachmentRef,
    now: DateTime<Utc>,
) -> Result<&'a proto::PeerAttachment, HeartbeatError> {
    let identity = state
        .facts
        .as_ref()
        .ok_or(HeartbeatError::MissingEnrollment)?
        .identity();
    if identity.owner() != owner {
        return Err(HeartbeatError::OwnerMismatch);
    }
    let previous = state.attachment.as_option().ok_or(HeartbeatError::Inactive)?;

    if reference.peer_id() != identity.peer_id()
        || previous.attachment_ref.connector_id.as_deref() != Some(reference.connector_id().as_str())
        || previous.attachment_ref.generation != Some(reference.generation())
    {
        return Err(HeartbeatError::Fenced);
    }
    if previous.status.and_then(|value| value.as_known()) != Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED) {
        return Err(HeartbeatError::Inactive);
    }

    if state::compare_time(&previous.observed_at, now).is_gt() {
        return Err(HeartbeatError::ClockRegression);
    }
    if !state::compare_time(&previous.expires_at, now).is_gt() {
        return Err(HeartbeatError::Expired);
    }
    Ok(previous)
}
