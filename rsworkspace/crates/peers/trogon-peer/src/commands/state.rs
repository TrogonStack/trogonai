use buffa::MessageField;
use trogon_decider::{Evolve, Terminal, TerminalCheck};
use trogonai_peers_proto::{PeerEventCase, v1alpha1 as proto};

pub use super::evolve_error::EvolveError;
use super::message_rules;
pub use super::peer_state::PeerState;
pub(super) use super::state_values::{compare_time, read_time, timestamp_seconds_supported, validate_attachment};

impl Terminal for PeerState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

impl Evolve<proto::PeerEvent> for PeerState {
    type Error = EvolveError;

    fn evolve(mut self, event: &proto::PeerEvent) -> Result<Self, Self::Error> {
        match event.event.as_ref().ok_or(EvolveError::MissingEvent)? {
            PeerEventCase::PeerEnrolled(event) => {
                if self.enrollment.is_set() {
                    return Err(EvolveError::AlreadyEnrolled);
                }
                let enrollment = event.enrollment.as_option().ok_or(EvolveError::MissingEnrollment)?;
                let facts = super::state_values::parse_enrollment_facts(enrollment)?;
                self.payload.enrollment = MessageField::some(enrollment.clone());
                self.facts = Some(facts);
            }
            PeerEventCase::PeerAttached(event) => {
                let enrollment = self.enrollment.as_option().ok_or(EvolveError::MissingEnrollment)?;
                let attachment = event
                    .attachment
                    .as_option()
                    .ok_or(EvolveError::MissingField { field: "attachment" })?;
                validate_attachment(enrollment, attachment)?;
                if attachment.status.and_then(|status| status.as_known())
                    != Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED)
                {
                    return Err(EvolveError::InvalidAttachment);
                }
                let observed = read_time(attachment.observed_at.as_option(), "attachment.observed_at")?;
                let generation = attachment
                    .attachment_ref
                    .generation
                    .ok_or(EvolveError::InvalidAttachment)?;
                if let Some(previous) = self.attachment.as_option() {
                    validate_attachment(enrollment, previous)?;
                    let previous_observed = read_time(previous.observed_at.as_option(), "attachment.observed_at")?;
                    let previous_expires = read_time(previous.expires_at.as_option(), "attachment.expires_at")?;
                    let previous_generation = previous
                        .attachment_ref
                        .generation
                        .ok_or(EvolveError::InvalidAttachment)?;
                    if previous_generation.checked_add(1) != Some(generation) || observed < previous_observed {
                        return Err(EvolveError::InvalidAttachment);
                    }
                    if previous.status.and_then(|status| status.as_known())
                        == Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED)
                        && observed < previous_expires
                    {
                        return Err(EvolveError::InvalidAttachment);
                    }
                } else if generation != 1 {
                    return Err(EvolveError::InvalidAttachment);
                }
                self.payload.attachment = MessageField::some(attachment.clone());
                self.payload.availability = Some(proto::PeerAvailability::PEER_AVAILABILITY_READY.into());
                self.payload.condition = None;
            }
            PeerEventCase::PeerHeartbeatRecorded(event) => {
                let enrollment = self.enrollment.as_option().ok_or(EvolveError::MissingEnrollment)?;
                let previous = self.attachment.as_option().ok_or(EvolveError::InvalidAttachment)?;
                let attachment = event.attachment.as_option().ok_or(EvolveError::InvalidAttachment)?;
                validate_attachment(enrollment, previous)?;
                validate_attachment(enrollment, attachment)?;
                let observed = read_time(attachment.observed_at.as_option(), "attachment.observed_at")?;
                let previous_observed = read_time(previous.observed_at.as_option(), "attachment.observed_at")?;
                let previous_expires = read_time(previous.expires_at.as_option(), "attachment.expires_at")?;
                if previous.attachment_ref != attachment.attachment_ref
                    || previous.status.and_then(|status| status.as_known())
                        != Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED)
                    || attachment.status != previous.status
                    || observed < previous_observed
                    || observed >= previous_expires
                {
                    return Err(EvolveError::InvalidAttachment);
                }
                let availability = event
                    .availability
                    .and_then(|value| value.as_known())
                    .ok_or(EvolveError::InvalidObservation)?;
                let condition = event
                    .condition
                    .map(|value| value.as_known().ok_or(EvolveError::InvalidObservation))
                    .transpose()?;
                let active_at = event
                    .active_at
                    .as_option()
                    .map(|at| read_time(Some(at), "active_at"))
                    .transpose()?;
                super::domain::PeerObservation::new(availability, condition, active_at)
                    .map_err(EvolveError::InvalidObservationValue)?;
                let previous_active = self
                    .active_at
                    .as_option()
                    .map(|at| read_time(Some(at), "active_at"))
                    .transpose()?;
                if active_at.is_some_and(|at| at > observed)
                    || previous_active.is_some_and(|old| active_at.is_none_or(|at| at < old))
                {
                    return Err(EvolveError::InvalidObservation);
                }
                self.payload.attachment = MessageField::some(attachment.clone());
                self.payload.availability = event.availability;
                self.payload.condition = event.condition;
                self.payload.active_at = event.active_at.clone();
            }
            PeerEventCase::PeerDetached(event) => {
                let enrollment = self.enrollment.as_option().ok_or(EvolveError::MissingEnrollment)?;
                let previous = self.attachment.as_option().ok_or(EvolveError::InvalidAttachment)?;
                validate_attachment(enrollment, previous)?;
                let at = read_time(event.detached_at.as_option(), "attachment.detached_at")?;
                let observed = read_time(previous.observed_at.as_option(), "attachment.observed_at")?;
                if previous.status.and_then(|status| status.as_known())
                    != Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED)
                    || event.attachment_ref != previous.attachment_ref
                    || at < observed
                {
                    return Err(EvolveError::InvalidAttachment);
                }
                self.payload.attachment = MessageField::some(proto::PeerAttachment {
                    attachment_ref: previous.attachment_ref.clone(),
                    status: Some(proto::AttachmentStatus::ATTACHMENT_STATUS_DETACHED.into()),
                    observed_at: event.detached_at.clone(),
                    expires_at: event.detached_at.clone(),
                });
            }
            PeerEventCase::PeerMessageAccepted(event) => {
                message_rules::fold_accepted(&mut self, event)?;
            }
            PeerEventCase::PeerMessageIntakeRecorded(event) => {
                message_rules::fold_intake(&mut self, event)?;
            }
            PeerEventCase::PeerMessageDisposed(event) => {
                message_rules::fold_disposed(&mut self, event)?;
            }
            PeerEventCase::PeerBatchPrepared(event) => {
                message_rules::fold_prepared(&mut self, event)?;
            }
            PeerEventCase::PeerBatchAcknowledged(event) => message_rules::fold_acknowledged(&mut self, event)?,
            PeerEventCase::PeerMessageSettled(event) => message_rules::fold_settled(&mut self, event)?,
        }
        Ok(self)
    }
}

pub fn initial_state() -> PeerState {
    PeerState::default()
}

pub fn evolve(state: PeerState, event: &proto::PeerEvent) -> Result<PeerState, EvolveError> {
    state.evolve(event)
}
