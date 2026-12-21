//! Publishes an [`EgressRecord`] for each connection and each read request
//! the proxy lets through, on a subject apart from the violations.
//!
//! A record that carried a credential upstream is always published. Others
//! share a per-lease rate limit, and the next record published says how many
//! the limit dropped before it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use trogon_sandbox_contract::{EgressRecord, LeaseId};
use trogon_sandbox_protocol::subjects::egress_record;

use crate::violation::{ViolationRateLimit, ViolationRateLimiter, ViolationSink, publish_json};

mod allowed_destination;
mod constants;
mod flow_records;

pub(crate) use allowed_destination::AllowedDestination;
pub use constants::{DEFAULT_MAX_RECORDS_PER_WINDOW, DEFAULT_RECORD_WINDOW};
pub(crate) use flow_records::FlowRecords;

/// The rate limit that records which carried no credential share by default.
pub fn default_record_rate_limit() -> ViolationRateLimit {
    ViolationRateLimit {
        max_events_per_window: DEFAULT_MAX_RECORDS_PER_WINDOW,
        window: DEFAULT_RECORD_WINDOW,
        ..ViolationRateLimit::default()
    }
}

pub struct EgressRecorder {
    lease_id: LeaseId,
    subject: String,
    sink: Arc<dyn ViolationSink>,
    limiter: Mutex<ViolationRateLimiter>,
    dropped: AtomicU64,
}

impl EgressRecorder {
    pub fn new(lease_id: LeaseId, sink: Arc<dyn ViolationSink>, limit: ViolationRateLimit) -> Self {
        Self {
            subject: egress_record(&lease_id),
            lease_id,
            sink,
            limiter: Mutex::new(ViolationRateLimiter::new(limit)),
            dropped: AtomicU64::new(0),
        }
    }

    pub(crate) fn lease_id(&self) -> &LeaseId {
        &self.lease_id
    }

    /// Publishes `record`, unless it carried no credential and the rate limit
    /// is spent, in which case it is only counted.
    pub(crate) async fn publish(&self, mut record: EgressRecord) {
        if !record.carried_credential() {
            let admitted = self
                .limiter
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .admit(&self.lease_id, Instant::now());
            if !admitted {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        record.dropped_before = self.dropped.swap(0, Ordering::Relaxed);
        publish_json(self.sink.as_ref(), self.subject.clone(), &record, "egress record").await;
    }
}

#[cfg(test)]
mod tests;
