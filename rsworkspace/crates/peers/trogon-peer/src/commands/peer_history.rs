use trogon_decider::Evolve;
use trogonai_peers_proto::{PeerEventCase, v1alpha1::PeerEvent};

use super::accepted_outbox::AcceptedOutbox;
use super::domain::IdempotencyKey;
use super::inbox_replacement::InboxReplacement;
use super::message_rules;
use super::state::{self, PeerState};
use super::{AcceptedMessage, EnrollmentFacts, EvolveError, IntakenMessage};

#[derive(Debug, Clone)]
pub struct PeerHistory {
    state: PeerState,
    accepted: Vec<AcceptedOutbox>,
    inbox: Vec<IntakenMessage>,
}

impl PeerHistory {
    pub fn initial() -> Self {
        Self {
            state: state::initial_state(),
            accepted: Vec::new(),
            inbox: Vec::new(),
        }
    }

    pub fn evolve(mut self, event: &PeerEvent) -> Result<Self, EvolveError> {
        match event.event.as_ref() {
            Some(PeerEventCase::PeerMessageAccepted(accepted)) => {
                self.accepted
                    .push(message_rules::fold_accepted(&mut self.state, accepted)?);
            }
            Some(PeerEventCase::PeerMessageIntakeRecorded(intake)) => {
                self.inbox.push(message_rules::fold_intake(&mut self.state, intake)?);
            }
            Some(PeerEventCase::PeerMessageDisposed(disposed)) => {
                let replacements = message_rules::fold_disposed(&mut self.state, disposed)?;
                self.replace_inbox_entries(replacements);
            }
            Some(PeerEventCase::PeerBatchPrepared(prepared)) => {
                let replacements = message_rules::fold_prepared(&mut self.state, prepared)?;
                self.replace_inbox_entries(replacements);
            }
            _ => self.state = self.state.evolve(event)?,
        }
        Ok(self)
    }

    fn replace_inbox_entries(&mut self, replacements: Vec<InboxReplacement>) {
        for replacement in replacements {
            // Receipt slots belong to this cursor's push-only inbox; no raw-state input can change its alignment.
            self.inbox[replacement.slot].entry = replacement.entry;
        }
    }

    pub fn state(&self) -> &PeerState {
        &self.state
    }

    pub fn enrollment(&self) -> Option<&EnrollmentFacts> {
        self.state.facts.as_ref()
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
