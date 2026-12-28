use super::{
    constants::MANAGED_TURN_LIMIT, message_error::MessageError, peer_state::PeerState, state_values::read_time,
};
use chrono::{DateTime, Utc};
use trogonai_proto::peers::v1alpha1::{PeerBatch, PeerTurnReserved, PreparationOutcome};

// Decide and replay must agree on the exact pending delivery and next attempt.
pub(super) fn reservation<'a>(
    state: &'a PeerState,
    message_id: &str,
    now: DateTime<Utc>,
) -> Result<(&'a PeerBatch, u32), MessageError> {
    if state.awaiting_human() {
        return Err(MessageError::DeferPresentation);
    }
    let batch = unacknowledged_singleton(state, message_id)?;
    require_prepared_inbox_entry(state, message_id, batch.batch_id.as_deref())?;
    if has_managed_reply(state, message_id) || now < read_time(batch.prepared_at.as_option(), "prepared_at")? {
        return Err(MessageError::InvalidTransition);
    }
    if let Some(previous) = latest_reservation(state, message_id)
        && now < read_time(previous.reserved_at.as_option(), "reserved_at")?
    {
        return Err(MessageError::InvalidTransition);
    }
    let used = state.turn_attempts(message_id);
    if used >= MANAGED_TURN_LIMIT {
        return Err(MessageError::TurnLimit);
    }
    Ok((batch, used + 1))
}

pub(super) fn unacknowledged_singleton<'a>(
    state: &'a PeerState,
    message_id: &str,
) -> Result<&'a PeerBatch, MessageError> {
    let mut pending = state.batches.iter().filter(|batch| state.batch_pending(batch));
    let batch = pending.next().ok_or(MessageError::InvalidTransition)?;
    if pending.next().is_some() {
        return Err(MessageError::InvalidTransition);
    }
    if batch.message_ids.as_slice() != [message_id] {
        return Err(MessageError::InvalidTransition);
    }
    Ok(batch)
}

pub(super) fn require_prepared_inbox_entry(
    state: &PeerState,
    message_id: &str,
    batch_id: Option<&str>,
) -> Result<(), MessageError> {
    let entry = state
        .inbox
        .iter()
        .find(|entry| entry.message.message_id.as_deref() == Some(message_id))
        .ok_or(MessageError::InvalidTransition)?;
    let receipt = entry.disposition.as_option().ok_or(MessageError::InvalidTransition)?;
    if receipt.batch_id.as_deref() != batch_id
        || receipt.outcome.and_then(|value| value.as_known())
            != Some(PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED)
    {
        return Err(MessageError::InvalidTransition);
    }
    Ok(())
}

pub(super) fn has_managed_reply(state: &PeerState, message_id: &str) -> bool {
    let key = format!("managed-reply-{message_id}");
    state.outbox.iter().any(|entry| {
        entry.idempotency_key.as_deref() == Some(key.as_str())
            || entry.message.reply_to_message_id.as_deref() == Some(message_id)
    })
}

pub(super) fn latest_reservation<'a>(state: &'a PeerState, message_id: &str) -> Option<&'a PeerTurnReserved> {
    state
        .turn_reservations
        .iter()
        .rev()
        .find(|reservation| reservation.message_id.as_deref() == Some(message_id))
}
