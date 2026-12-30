use trogon_peer::{
    CollaborationRef, EnrollmentIdentity, InstallationId, NativeSessionId, PeerHistory, PeerId, TrustedPeerOwner,
};
use trogon_peer_service::ManagedPeerPolicy;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::peers::v1alpha1::PreparationOutcome;

use super::{Host, constants::PEER_LIMIT};

#[derive(Clone, PartialEq)]
pub(super) struct Binding {
    pub identity: EnrollmentIdentity,
    pub team: String,
    pub agent: String,
    pub revision: u64,
    pub collaboration: CollaborationRef,
}

pub(super) struct Member {
    pub binding: Binding,
    pub history: PeerHistory,
    pub pending_delivery: bool,
}

// run_claimed records a busy heartbeat, preparation, a turn reservation,
// a reply and acknowledgment. Periodic heartbeats and retries cost extra.
const PRIVATE_PROCESSING_EVENTS: u64 = 5;

fn private_claim_events(state: &trogon_peer::PeerState) -> u64 {
    let Some(batch) = state.batches.iter().find(|batch| state.batch_pending(batch)) else {
        return PRIVATE_PROCESSING_EVENTS;
    };
    // Recovery reuses the prepared batch. With a committed managed reply
    // only the busy heartbeat and acknowledgment still need Peer events.
    if let [id] = batch.message_ids.as_slice()
        && state.outbox.iter().any(|entry| {
            entry
                .idempotency_key
                .as_deref()
                .and_then(|key| key.strip_prefix("managed-reply-"))
                == Some(id.as_str())
                && entry.message.reply_to_message_id.as_ref() == Some(id)
        })
    {
        return 2;
    }
    PRIVATE_PROCESSING_EVENTS - 1
}

impl Member {
    pub(super) fn can_receive_private_assignment(&self) -> bool {
        // Before selection the worker also needs an event for intake.
        self.remaining_events() > PRIVATE_PROCESSING_EVENTS
    }

    pub(super) fn can_claim_private_request(&self) -> bool {
        self.remaining_events() >= private_claim_events(self.history.state())
    }

    fn remaining_events(&self) -> u64 {
        trogon_peer_service::MAX_HISTORY_EVENTS.saturating_sub(self.history.event_count())
    }

    pub(super) fn delivery_status(&self, id: &str) -> &'static str {
        let state = self.history.state();
        if state.retirement(id).is_some() {
            return "retired";
        }
        let receipt = state.dispositions.iter().find(|r| r.message_id.as_deref() == Some(id));
        if let Some(r) = receipt {
            return match r.outcome.and_then(|o| o.as_known()) {
                Some(PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED) => {
                    if state
                        .batches
                        .iter()
                        .any(|b| b.batch_id == r.batch_id && b.acknowledged_at.is_set())
                    {
                        "acknowledged"
                    } else {
                        "prepared"
                    }
                }
                Some(PreparationOutcome::PREPARATION_OUTCOME_EXPIRED) => "expired",
                Some(PreparationOutcome::PREPARATION_OUTCOME_CANCELLED) => "cancelled",
                _ => "unavailable",
            };
        }
        if state.inbox.iter().any(|e| e.message.message_id.as_deref() == Some(id)) {
            "queued"
        } else {
            "accepted"
        }
    }

    pub fn id(&self) -> &PeerId {
        self.binding.identity.peer_id()
    }
}

pub(super) struct Directory(pub Vec<Member>);

impl Directory {
    pub fn target(&self, peer: &str) -> Option<&Member> {
        self.0.iter().find(|m| m.id().as_str() == peer)
    }

    // Both sender admission and signed inspection use the full Team directory,
    // before supervisor routing hides other Sessions of the same Agent.
    pub(super) fn outstanding_direct_messages(&self, team: &str, agent: &str) -> Result<u64, Error> {
        let mut count = 0_u64;
        for member in &self.0 {
            if member.binding.team != team || member.binding.agent != agent {
                continue;
            }
            for entry in &member.history.state().outbox {
                if entry.private_role.is_set() || entry.settlement.is_set() {
                    continue;
                }
                let key = entry
                    .idempotency_key
                    .as_deref()
                    .filter(|k| !k.is_empty())
                    .ok_or(Error::InvalidHistory)?;
                if let Some(parent) = key.strip_prefix("managed-reply-")
                    && entry.message.reply_to_message_id.as_deref() == Some(parent)
                {
                    continue;
                }
                count = count.checked_add(1).ok_or(Error::InvalidHistory)?;
            }
        }
        Ok(count)
    }

    // A pending singleton owns one slot from its first durable reservation
    // through acknowledgment or retirement. Retries spend attempts in that
    // slot, even if the worker or its attachment has been replaced.
    pub(super) fn active_handoffs(&self, team: &str, agent: &str) -> Result<u64, Error> {
        let mut count = 0_u64;
        for member in &self.0 {
            if member.binding.team != team || member.binding.agent != agent {
                continue;
            }
            let state = member.history.state();
            for batch in state.batches.iter().filter(|batch| state.batch_pending(batch)) {
                for id in &batch.message_ids {
                    if state.turn_attempts(id) > 0 {
                        count = count.checked_add(1).ok_or(Error::InvalidHistory)?;
                    }
                }
            }
        }
        Ok(count)
    }

    pub fn policy(&self, binding: &Binding) -> Result<ManagedPeerPolicy, Error> {
        let visible = self
            .0
            .iter()
            .filter(|m| m.binding.team == binding.team && m.binding.collaboration == binding.collaboration)
            .map(|m| m.id().clone())
            .collect();
        ManagedPeerPolicy::new(binding.identity.clone(), binding.collaboration.clone(), visible)
            .map_err(|_| Error::Denied)
    }
}

impl Host {
    pub(super) async fn enrolled_binding(&self, owner: &TrustedPeerOwner) -> Result<Binding, Error> {
        Ok(self.enrolled_member(owner).await?.binding)
    }

    pub(super) async fn enrolled_member(&self, owner: &TrustedPeerOwner) -> Result<Member, Error> {
        let binding = self.binding(owner).await?;
        let history = self
            .store
            .history(binding.identity.peer_id())
            .await
            .map_err(|_| Error::Unavailable)?;
        let facts = history.enrollment().ok_or(Error::Denied)?;
        if facts.identity() != &binding.identity || facts.collaboration() != &binding.collaboration {
            return Err(Error::Denied);
        }
        Ok(Member {
            binding,
            history,
            pending_delivery: false,
        })
    }

    pub(super) async fn binding(&self, owner: &TrustedPeerOwner) -> Result<Binding, Error> {
        if owner.tenant().as_str() != self.tenant.as_str() {
            return Err(Error::Denied);
        }
        let session = self.access.resolve(owner.caller().as_str()).await?;
        let identity = EnrollmentIdentity::new(
            owner.clone(),
            InstallationId::new(session.installation_id).map_err(|_| Error::Denied)?,
            NativeSessionId::new(session.native_session_id).map_err(|_| Error::Denied)?,
        );
        Ok(Binding {
            identity,
            team: session.team_id,
            agent: session.agent_id,
            revision: session.agent_revision,
            collaboration: CollaborationRef::new(session.collaboration_ref).map_err(|_| Error::Denied)?,
        })
    }

    // Enumerate retained histories, including offline peers. A display name or a current
    // attachment is never evidence that a Session still has access.
    pub(super) async fn directory(&self, team: Option<&str>) -> Result<Directory, Error> {
        let ids = self.store.enrolled(PEER_LIMIT).await.map_err(|_| Error::Unavailable)?;
        let mut members = Vec::new();
        for id in ids {
            let history = self.store.history(&id).await.map_err(|_| Error::Unavailable)?;
            let facts = history.enrollment().ok_or(Error::InvalidHistory)?;
            let binding = match self.binding(facts.identity().owner()).await {
                Ok(value) => value,
                Err(Error::Denied | Error::AgentUnavailable | Error::NotFound) => continue,
                Err(error) => return Err(error),
            };
            if team.is_some_and(|team| team != binding.team)
                || &binding.identity != facts.identity()
                || &binding.collaboration != facts.collaboration()
            {
                continue;
            }
            members.push(Member {
                binding,
                history,
                pending_delivery: false,
            });
        }
        Ok(Directory(members))
    }
}

#[cfg(test)]
mod tests {
    use super::private_claim_events;
    use trogon_peer::PeerState;
    use trogonai_proto::peers::v1alpha1::{MessageMetadata, OutboxEntry, PeerBatch};

    #[test]
    fn private_recovery_reuses_only_the_matching_committed_reply() {
        let mut state = PeerState::default();
        assert_eq!(private_claim_events(&state), 5);
        state.batches.push(PeerBatch {
            message_ids: vec!["request".into()],
            ..Default::default()
        });
        assert_eq!(private_claim_events(&state), 4);
        state.outbox.push(OutboxEntry {
            idempotency_key: Some("managed-reply-other".into()),
            message: MessageMetadata {
                reply_to_message_id: Some("request".into()),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
        assert_eq!(private_claim_events(&state), 4);
        state.outbox[0].idempotency_key = Some("managed-reply-request".into());
        assert_eq!(private_claim_events(&state), 2);
        state.outbox[0].message = MessageMetadata {
            reply_to_message_id: Some("other".into()),
            ..Default::default()
        }
        .into();
        assert_eq!(private_claim_events(&state), 4);
    }
}
