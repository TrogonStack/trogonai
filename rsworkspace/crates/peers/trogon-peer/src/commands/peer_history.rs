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

    pub fn evolve(self, event: &PeerEvent) -> Result<Self, EvolveError> {
        let mut history = self;
        match event.event.as_ref() {
            Some(PeerEventCase::PeerMessageAccepted(accepted)) => {
                history
                    .accepted
                    .push(message_rules::fold_accepted(&mut history.state, accepted)?);
            }
            Some(PeerEventCase::PeerMessageIntakeRecorded(intake)) => {
                history
                    .inbox
                    .push(message_rules::fold_intake(&mut history.state, intake)?);
            }
            Some(PeerEventCase::PeerMessageDisposed(disposed)) => {
                let replacements = message_rules::fold_disposed(&mut history.state, disposed)?;
                history.replace_inbox_entries(replacements);
            }
            Some(PeerEventCase::PeerBatchPrepared(prepared)) => {
                let replacements = message_rules::fold_prepared(&mut history.state, prepared)?;
                history.replace_inbox_entries(replacements);
            }
            _ => history.state = history.state.evolve(event)?,
        }
        Ok(history)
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
