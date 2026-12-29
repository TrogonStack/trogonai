use std::collections::BTreeSet;

use trogon_decider::{DeciderState, Evolve};
use trogonai_proto::board::watchers::{DeadLetterEventCase, v1};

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

    fn evolve(mut self, event: &v1::DeadLetterEvent) -> Result<Self, Self::Error> {
        match event.event.as_ref() {
            Some(DeadLetterEventCase::DeliveryDeadLettered(event)) => {
                self.deliveries.insert(dead_letter_from_proto(event).delivery_id);
            }
            None => return Err(DeadLetterEvolveError::Invalid("dead letter event")),
        }
        Ok(self)
    }
}

impl DeciderState<v1::DeadLetterEvent> for DeadLetters {
    fn is_terminal(&self) -> bool {
        false
    }
}
