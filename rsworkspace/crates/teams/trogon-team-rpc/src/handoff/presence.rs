use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::{
    convert::datetime_from_timestamp,
    peers::v1alpha1::{AttachmentStatus, DeliveryCapability, PeerAvailability, PeerCondition},
    teams::ManagedAgentPresence,
};

use super::directory::Member;

fn history_capacity(events: u64) -> &'static str {
    match trogon_peer_service::MAX_HISTORY_EVENTS.saturating_sub(events) {
        0 => "exhausted",
        1..=128 => "low",
        _ => "available",
    }
}

// One observation per verified binding. Several Sessions may pin different
// revisions of one Agent. Never combine their availability or wake capability.
pub(super) fn observe(member: &Member, now_ms: i64) -> Result<ManagedAgentPresence, Error> {
    let state = member.history.state();
    let mut observation = ManagedAgentPresence {
        agent_id: Some(member.binding.agent.clone()),
        agent_revision: Some(member.binding.revision),
        availability: Some("offline".into()),
        condition: None,
        delivery_capability: None,
        expires_at_ms: Some(0),
        private_role_id: None,
        private_max_budget: None,
        // Reattaching renews a lease but never resets the Peer stream.
        history_capacity: Some(history_capacity(member.history.event_count()).into()),
    };
    if state.attachment.status.and_then(|value| value.as_known()) != Some(AttachmentStatus::ATTACHMENT_STATUS_ATTACHED)
    {
        return Ok(observation);
    }
    let expiry = datetime_from_timestamp(state.attachment.expires_at.as_option().ok_or(Error::InvalidHistory)?)
        .map_err(|_| Error::InvalidHistory)?
        .timestamp_millis();
    if expiry <= now_ms {
        return Ok(observation);
    }
    observation.expires_at_ms = Some(expiry);
    observation.availability = Some(
        match state.availability.and_then(|value| value.as_known()) {
            Some(PeerAvailability::PEER_AVAILABILITY_READY) => "ready",
            Some(PeerAvailability::PEER_AVAILABILITY_BUSY) => "busy",
            Some(PeerAvailability::PEER_AVAILABILITY_BLOCKED) => "blocked",
            Some(PeerAvailability::PEER_AVAILABILITY_DRAINING) => "draining",
            _ => "unknown",
        }
        .into(),
    );
    observation.condition = match state.condition.and_then(|value| value.as_known()) {
        Some(PeerCondition::PEER_CONDITION_RATE_LIMIT) => Some("rate_limit"),
        Some(PeerCondition::PEER_CONDITION_AUTHENTICATION) => Some("authentication"),
        Some(PeerCondition::PEER_CONDITION_BUDGET) => Some("budget"),
        Some(PeerCondition::PEER_CONDITION_APPROVAL) => Some("approval"),
        Some(PeerCondition::PEER_CONDITION_INPUT) => Some("input"),
        Some(PeerCondition::PEER_CONDITION_FAILED) => Some("failed"),
        _ => None,
    }
    .map(str::to_owned);
    observation.delivery_capability = Some(
        match state.delivery_capability.and_then(|value| value.as_known()) {
            Some(DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE) => "autonomous_idle_wake",
            Some(DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER) => {
                // Peer replay validates the pair and clears it when omitted.
                // Only expose the live Session's own heartbeat observation.
                observation.private_role_id.clone_from(&state.private_role_id);
                observation.private_max_budget = state.private_max_budget;
                "private_role_worker"
            }
            _ => "on_user_prompt",
        }
        .into(),
    );
    Ok(observation)
}

#[cfg(test)]
mod tests {
    use super::history_capacity;
    use trogon_peer_service::MAX_HISTORY_EVENTS;

    #[test]
    fn history_warning_reserves_no_capacity_and_counts_only_remaining_events() {
        assert_eq!(history_capacity(0), "available");
        assert_eq!(history_capacity(MAX_HISTORY_EVENTS - 129), "available");
        assert_eq!(history_capacity(MAX_HISTORY_EVENTS - 128), "low");
        assert_eq!(history_capacity(MAX_HISTORY_EVENTS - 1), "low");
        assert_eq!(history_capacity(MAX_HISTORY_EVENTS), "exhausted");
    }
}
