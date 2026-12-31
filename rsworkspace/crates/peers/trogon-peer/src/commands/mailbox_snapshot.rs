use std::collections::{HashMap, HashSet};

use trogonai_proto::peers::{state_v1alpha1::PeerState, v1alpha1 as proto};

use super::domain::BatchId;
use super::evolve_error::EvolveError::{self, InvalidMessageTransition};
use super::message_values::{metadata, outbox_entry, pending_inbox, receipt_matches_message, validate_receipt, value};
use super::state_values::{read_time, required};

pub(super) fn validate(state: &PeerState) -> Result<(), EvolveError> {
    if state.next_intake_ordinal != Some(state.inbox.len() as u64 + 1) {
        return Err(InvalidMessageTransition);
    }
    let Some(enrollment) = state.enrollment.as_option() else {
        return if state.inbox.is_empty() && state.dispositions.is_empty() {
            Ok(())
        } else {
            Err(EvolveError::MissingEnrollment)
        };
    };
    validate_outbox(state, enrollment)?;
    let mut receipts = HashMap::new();
    for (revision, receipt) in (1..).zip(&state.dispositions) {
        validate_receipt(receipt)?;
        let id = required(&receipt.message_id, "receipt.message_id")?;
        if receipt.recipient_peer_id != enrollment.peer_id
            || receipt.recipient_revision != Some(revision)
            || receipts.insert(id, receipt).is_some()
        {
            return Err(InvalidMessageTransition);
        }
    }

    let mut ids = HashSet::new();
    let mut prepared = HashMap::new();
    for (ordinal, entry) in (1..).zip(&state.inbox) {
        let message = entry
            .message
            .as_option()
            .ok_or(EvolveError::MissingField { field: "inbox.message" })?;
        metadata(message)?;
        let id = required(&message.message_id, "message_id")?;
        let receipt = receipts.remove(id);
        if entry.intake_ordinal != Some(ordinal)
            || message.recipient_peer_id != enrollment.peer_id
            || message.collaboration_ref != enrollment.collaboration_ref
            || !ids.insert(id)
            || entry.disposition.as_option() != receipt
            || receipt.is_some_and(|r| !receipt_matches_message(r, message))
        {
            return Err(InvalidMessageTransition);
        }
        if let Some(receipt) = receipt.filter(|r| r.batch_id.is_some()) {
            prepared.insert(id, receipt);
        }
    }
    // Unavailable and expired messages may be disposed before intake.
    if receipts.values().any(|receipt| receipt.batch_id.is_some()) {
        return Err(InvalidMessageTransition);
    }
    let mut batches = HashSet::new();
    let mut awaiting_ack = false;
    for batch in &state.batches {
        let id = required(&batch.batch_id, "batch_id")?;
        value(BatchId::new(id), "batch_id")?;
        let at = read_time(batch.prepared_at.as_option(), "prepared_at")?;
        if awaiting_ack || !batches.insert(id) || !(1..=4).contains(&batch.message_ids.len()) {
            return Err(InvalidMessageTransition);
        }
        if let Some(ack) = batch.acknowledged_at.as_option() {
            if read_time(Some(ack), "acknowledged_at")? < at {
                return Err(InvalidMessageTransition);
            }
        } else {
            awaiting_ack = true;
        }
        for message_id in &batch.message_ids {
            let receipt = prepared.remove(message_id.as_str()).ok_or(InvalidMessageTransition)?;
            if receipt.batch_id != batch.batch_id || receipt.decided_at != batch.prepared_at {
                return Err(InvalidMessageTransition);
            }
        }
    }
    let (count, bytes) = pending_inbox(state);
    if !prepared.is_empty() || count > 64 || bytes > 131072 {
        return Err(InvalidMessageTransition);
    }
    Ok(())
}

fn validate_outbox(state: &PeerState, enrollment: &proto::PeerEnrollment) -> Result<(), EvolveError> {
    let mut keys = HashSet::new();
    let mut ids = HashSet::new();
    let mut pending = 0;
    let mut bytes = 0u64;
    let mut previous = None;
    for (index, entry) in state.outbox.iter().enumerate() {
        let parsed = outbox_entry(entry)?;
        let at = parsed.metadata.accepted_at;
        if Some(parsed.metadata.sender.as_str()) != enrollment.peer_id.as_deref()
            || Some(parsed.metadata.collaboration.as_str()) != enrollment.collaboration_ref.as_deref()
            || !keys.insert(&entry.idempotency_key)
            || !ids.insert(&entry.message.message_id)
            || previous.is_some_and(|last| at < last)
        {
            return Err(InvalidMessageTransition);
        }
        if let Some(first) = index.checked_sub(10).and_then(|index| state.outbox.get(index))
            && at - read_time(first.message.accepted_at.as_option(), "accepted_at")? < chrono::Duration::seconds(60)
        {
            return Err(InvalidMessageTransition);
        }
        previous = Some(at);
        if !entry.settlement.is_set() {
            pending += 1;
            bytes += u64::from(parsed.metadata.content.size);
        }
    }
    if pending > 16 || bytes > 32768 {
        return Err(InvalidMessageTransition);
    }
    Ok(())
}
