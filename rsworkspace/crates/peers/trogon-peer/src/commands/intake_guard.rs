use super::state::PeerState;

use super::accepted_message::AcceptedMessage;
use super::state_values;

pub(super) fn recipient_evidence(state: &PeerState, evidence: &AcceptedMessage) -> Result<(), super::MessageError> {
    let identity = state
        .facts
        .as_ref()
        .ok_or(super::MessageError::MissingEnrollment)?
        .identity();
    if identity.peer_id() != &evidence.recipient {
        return Err(super::MessageError::RecipientMismatch);
    }
    if identity.owner().tenant() != &evidence.tenant {
        return Err(super::MessageError::TenantMismatch);
    }
    if state.enrollment.collaboration_ref != evidence.message.collaboration_ref {
        return Err(super::MessageError::CollaborationMismatch);
    }
    Ok(())
}

pub(super) fn observed_at(
    evidence: &AcceptedMessage,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), super::MessageError> {
    super::command_time::message_time(now, "receipt.decided_at")?;
    if state_values::compare_time(&evidence.message.accepted_at, now).is_gt() {
        return Err(super::MessageError::InvalidTransition);
    }
    Ok(())
}
pub(super) fn prior_intake(state: &PeerState, evidence: &AcceptedMessage) -> Result<(), super::MessageError> {
    let prior = state
        .inbox
        .iter()
        .find(|e| e.message.message_id == evidence.message.message_id);
    if prior.is_some_and(|e| e.message.as_option() != Some(&evidence.message)) {
        return Err(super::MessageError::Conflict);
    }
    if let Some(receipt) = state
        .dispositions
        .iter()
        .find(|r| r.message_id == evidence.message.message_id)
    {
        return Err(super::MessageError::AlreadyDisposed(Box::new(receipt.clone())));
    }
    if let Some(entry) = prior {
        return Err(super::MessageError::AlreadyIntaken(Box::new(entry.clone())));
    }
    Ok(())
}
