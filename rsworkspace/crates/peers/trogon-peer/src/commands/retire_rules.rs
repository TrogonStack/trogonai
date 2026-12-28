use super::{
    constants::MANAGED_TURN_LIMIT,
    domain::{BatchId, MessageId, PeerId, PeerValueError},
    message_error::MessageError,
    peer_state::PeerState,
    state_values::{self, read_time, required},
    turn_rules,
};
use chrono::{DateTime, Utc};
use trogonai_proto::peers::v1alpha1::{AttachmentStatus, PeerBatch, PeerBatchRetired};

/// Decide and replay must agree on the exact exhausted singleton retirement.
pub(super) fn retirement<'a>(
    state: &'a PeerState,
    peer: &PeerId,
    event: &PeerBatchRetired,
) -> Result<&'a PeerBatch, MessageError> {
    let enrollment = state
        .enrollment
        .as_option()
        .ok_or(super::EvolveError::MissingEnrollment)?;
    let identity = state_values::parse_enrollment(enrollment)?;
    if identity.peer_id() != peer {
        return Err(MessageError::RecipientMismatch);
    }

    let batch_id = required(&event.batch_id, "batch_id")?;
    let message_id = required(&event.message_id, "message_id")?;
    value(BatchId::new(batch_id), "batch_id")?;
    value(MessageId::new(message_id), "message_id")?;
    let actor_id = required(&event.actor_id, "actor_id")?;
    let request_id = required(&event.request_id, "request_id")?;
    let reason = required(&event.reason, "reason")?;
    value(audit_text(actor_id, 1024), "actor_id")?;
    value(audit_text(request_id, 256), "request_id")?;
    value(audit_text(reason, 4096), "reason")?;
    let revision = event
        .revision
        .ok_or(super::EvolveError::MissingField { field: "revision" })?;
    if revision < 2 {
        return Err(MessageError::InvalidTransition);
    }
    let retired_at = read_time(event.retired_at.as_option(), "retired_at")?;
    if retired_at.timestamp_subsec_nanos() >= 1_000_000_000 {
        return Err(super::EvolveError::TimestampRange { field: "retired_at" }.into());
    }

    if state.retirement(message_id).is_some() {
        return Err(MessageError::AlreadyRetired);
    }
    if state
        .retirements
        .iter()
        .any(|retirement| retirement.batch_id.as_deref() == Some(batch_id))
    {
        return Err(MessageError::InvalidTransition);
    }

    let batch = turn_rules::unacknowledged_singleton(state, message_id)?;
    if batch.batch_id.as_deref() != Some(batch_id) {
        return Err(MessageError::InvalidTransition);
    }
    require_original_prepared(state, message_id, batch.batch_id.as_deref())?;
    if turn_rules::has_managed_reply(state, message_id) {
        return Err(MessageError::InvalidTransition);
    }
    if state.turn_attempts(message_id) != MANAGED_TURN_LIMIT {
        return Err(MessageError::InvalidTransition);
    }
    require_detached_after_reservation(state, message_id, retired_at)?;
    Ok(batch)
}

fn require_original_prepared(state: &PeerState, message_id: &str, batch_id: Option<&str>) -> Result<(), MessageError> {
    let entry = state
        .inbox
        .iter()
        .find(|entry| entry.message.message_id.as_deref() == Some(message_id))
        .ok_or(MessageError::InvalidTransition)?;
    if entry.message.reply_to_message_id.is_some() {
        return Err(MessageError::InvalidTransition);
    }
    turn_rules::require_prepared_inbox_entry(state, message_id, batch_id)
}

fn require_detached_after_reservation(
    state: &PeerState,
    message_id: &str,
    retired_at: DateTime<Utc>,
) -> Result<(), MessageError> {
    let enrollment = state
        .enrollment
        .as_option()
        .ok_or(super::EvolveError::MissingEnrollment)?;
    let attachment = state
        .attachment
        .as_option()
        .ok_or(super::EvolveError::InvalidAttachment)?;
    state_values::validate_attachment(enrollment, attachment)?;
    if attachment.status.and_then(|status| status.as_known()) != Some(AttachmentStatus::ATTACHMENT_STATUS_DETACHED) {
        return Err(MessageError::InvalidTransition);
    }
    let detached_at = read_time(attachment.observed_at.as_option(), "attachment.observed_at")?;
    if retired_at < detached_at {
        return Err(MessageError::InvalidTransition);
    }
    let reserved_at = read_time(
        turn_rules::latest_reservation(state, message_id)
            .ok_or(MessageError::InvalidTransition)?
            .reserved_at
            .as_option(),
        "reserved_at",
    )?;
    if retired_at < reserved_at {
        return Err(MessageError::InvalidTransition);
    }
    Ok(())
}

fn audit_text(value: &str, maximum: usize) -> Result<(), PeerValueError> {
    if value.trim().is_empty() {
        return Err(PeerValueError::Empty);
    }
    if value.len() > maximum {
        return Err(PeerValueError::TooLong { maximum });
    }
    if value.chars().any(char::is_control) {
        return Err(PeerValueError::InvalidCharacter);
    }
    Ok(())
}

fn value<T>(result: Result<T, PeerValueError>, field: &'static str) -> Result<T, MessageError> {
    result.map_err(|source| MessageError::InvalidState(super::EvolveError::InvalidValue { field, source }))
}
