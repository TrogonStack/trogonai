use std::collections::BTreeSet;
use std::time::SystemTime;

use trogon_sandbox_contract::{DestinationActivity, MAX_ACTIVITY_BINDINGS, SecretName};

/// The counts kept for one destination.
#[derive(Debug)]
pub(super) struct Tally {
    pub(super) connections: u64,
    pub(super) requests: u64,
    pub(super) denied: u64,
    pub(super) bytes_sent: u64,
    bindings: BTreeSet<SecretName>,
    /// The log's clock at the last update.
    pub(super) last_seen: u64,
    last_at: SystemTime,
}

impl Default for Tally {
    fn default() -> Self {
        Self {
            connections: 0,
            requests: 0,
            denied: 0,
            bytes_sent: 0,
            bindings: BTreeSet::new(),
            last_seen: 0,
            last_at: SystemTime::now(),
        }
    }
}

impl Tally {
    /// Notes `bindings`, keeping the first [`MAX_ACTIVITY_BINDINGS`] names.
    pub(super) fn bind<'a>(&mut self, bindings: impl IntoIterator<Item = &'a SecretName>) {
        for binding in bindings {
            if self.bindings.contains(binding) {
                continue;
            }
            if self.bindings.len() >= MAX_ACTIVITY_BINDINGS {
                return;
            }
            self.bindings.insert(binding.clone());
        }
    }

    pub(super) fn touch(&mut self, tick: u64) {
        self.last_seen = tick;
        self.last_at = SystemTime::now();
    }

    pub(super) fn activity(&self, host: &str, port: u16) -> DestinationActivity {
        DestinationActivity {
            host: host.to_string(),
            port,
            connections: self.connections,
            requests: self.requests,
            denied: self.denied,
            bytes_sent: self.bytes_sent,
            bindings: self.bindings.iter().cloned().collect(),
            last_at: self.last_at,
        }
    }
}
