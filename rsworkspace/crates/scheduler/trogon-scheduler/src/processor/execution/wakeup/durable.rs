use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_std::time::{EpochClock, SystemClock};

use super::journal::WakeupAppendJournal;
use super::{RRuleWakeupError, RRuleWakeupOutcome, RRuleWakeupProcessor};
use crate::commands::domain::ScheduleId;

pub struct DurableRRuleWakeupProcessor<E, J, C = SystemClock> {
    event_store: E,
    journal: J,
    clock: C,
}

impl<E, J> DurableRRuleWakeupProcessor<E, J> {
    pub fn new(event_store: E, journal: J) -> Self {
        Self::with_clock(event_store, journal, SystemClock)
    }
}

impl<E, J, C> DurableRRuleWakeupProcessor<E, J, C> {
    pub fn with_clock(event_store: E, journal: J, clock: C) -> Self {
        Self { event_store, journal, clock }
    }
}

impl<E, J, C> DurableRRuleWakeupProcessor<E, J, C>
where
    E: StreamRead<ScheduleId> + StreamAppend<ScheduleId> + Clone,
    J: WakeupAppendJournal,
    C: EpochClock + Clone,
{
    pub async fn process(&self, subject: &str, payload: &[u8]) -> Result<RRuleWakeupOutcome, RRuleWakeupError> {
        let _ = &self.journal;
        RRuleWakeupProcessor::with_clock(self.event_store.clone(), self.clock.clone()).process(subject, payload).await
    }
}

#[cfg(test)]
mod tests;
