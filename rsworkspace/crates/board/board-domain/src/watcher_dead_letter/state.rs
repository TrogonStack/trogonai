use std::collections::BTreeSet;

use trogon_decider::{Evolve, Terminal, TerminalCheck};
use trogonai_board_coordination_proto::watchers::{DeadLetterEventCase, v1};

use super::{DeadLetterEvolveError, proto::dead_letter_from_proto};

/// The deliveries of one watcher that were dead-lettered, by delivery id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeadLetters {
    deliveries: BTreeSet<String>,
}

impl DeadLetters {
    pub fn contains(&self, delivery_id: &str) -> bool {
        self.deliveries.contains(delivery_id)
    }
}

impl Evolve<v1::DeadLetterEvent> for DeadLetters {
    type Error = DeadLetterEvolveError;

    fn evolve(self, event: &v1::DeadLetterEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref() {
            Some(DeadLetterEventCase::DeliveryDeadLettered(event)) => {
                state.deliveries.insert(dead_letter_from_proto(event).delivery_id);
            }
            None => return Err(DeadLetterEvolveError::Invalid("dead letter event")),
        }
        Ok(state)
    }
}

impl Terminal for DeadLetters {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}
