//! Counts the model calls a headless run makes, for the line that reports it.
//!
//! An interactive session journals every network call for `/trace`. A headless run has
//! nobody to show that journal to, so it keeps only the tally the result line reports:
//! how many model calls the run made, by what each was for, and how many requests they
//! took once retries are included.

use std::sync::{Mutex, PoisonError};

use trogonai_harness_agent::gateway_step::NetworkJournal;
use trogonai_harness_gateway::{ModelCallCounts, TracedNetworkCall};

/// The model calls a headless run has made so far.
#[derive(Debug, Default)]
pub(crate) struct ModelCallCounter {
    counts: Mutex<ModelCallCounts>,
}

impl ModelCallCounter {
    /// The calls counted so far.
    pub(crate) fn counts(&self) -> ModelCallCounts {
        *self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl NetworkJournal for ModelCallCounter {
    fn record(&self, call: TracedNetworkCall) {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner).record(&call);
    }
}
