use super::accepted_outbox::AcceptedOutbox;
use super::domain::IdempotencyKey;
use super::state::PeerState;
use super::state::{self, ProjectionUpdate};
use super::{AcceptedMessage, EnrollmentFacts, EvolveError, IntakenMessage};
use trogonai_proto::peers::v1alpha1::PeerEvent;

#[derive(Debug, Clone)]
pub struct PeerHistory {
    state: PeerState,
    enrollment: Option<EnrollmentFacts>,
    accepted: Vec<AcceptedOutbox>,
    inbox: Vec<IntakenMessage>,
    event_count: u64,
}

impl PeerHistory {
    pub fn initial() -> Self {
        Self {
            state: state::initial_state(),
            enrollment: None,
            accepted: Vec::new(),
            inbox: Vec::new(),
            event_count: 0,
        }
    }

    pub fn evolve(self, event: &PeerEvent) -> Result<Self, EvolveError> {
        let transition = state::transition(self.state, event)?;
        let mut enrollment = self.enrollment;
        let mut accepted = self.accepted;
        let mut inbox = self.inbox;
        match transition.update {
            Some(ProjectionUpdate::Enrolled(facts)) => enrollment = Some(facts),
            Some(ProjectionUpdate::Accepted(message)) => accepted.push(*message),
            Some(ProjectionUpdate::Intaken(message)) => inbox.push(*message),
            Some(ProjectionUpdate::InboxReplacements(replacements)) => {
                for replacement in replacements {
                    // Receipt slots belong to this cursor's push-only inbox; no raw-state input can change its alignment.
                    inbox[replacement.slot].entry = replacement.entry;
                }
            }
            None => {}
        }
        Ok(Self {
            state: transition.state,
            enrollment,
            accepted,
            inbox,
            event_count: self.event_count + 1,
        })
    }

    pub fn state(&self) -> &PeerState {
        &self.state
    }

    /// Number of facts replayed for this Peer, independent of broker sequence.
    pub fn event_count(&self) -> u64 {
        self.event_count
    }

    pub fn enrollment(&self) -> Option<&EnrollmentFacts> {
        self.enrollment.as_ref()
    }

    pub fn accepted(&self, key: &IdempotencyKey) -> Option<&AcceptedMessage> {
        self.accepted
            .iter()
            .find(|entry| &entry.key == key)
            .map(|entry| &entry.evidence)
    }

    pub fn inbox(&self) -> std::slice::Iter<'_, IntakenMessage> {
        self.inbox.iter()
    }

    pub fn into_state(self) -> PeerState {
        self.state
    }
}
